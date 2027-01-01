import { useGT, useMessages } from "gt-react";
import { AlertCircleIcon } from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import { formatCompactTokenCount } from "../composerTelemetry.logic";
import type {
  ComposerTelemetryDialogModel,
  TelemetryJumpTarget,
  TokenBreakdownRow,
} from "../composerTelemetryDialog.logic";
import { StackedBar, type TelemetryStackedSegment } from "./TelemetryStackedBar";
import { TelemetryTurnTrendsChart } from "./TelemetryTurnTrendsChart";
import {
  formatCompactDuration,
  formatOtherTimeDescription,
  formatSpeedDescription,
  isJumpTargetActionable,
  UNAVAILABLE_DASH,
} from "./telemetryFormat";
import type { TelemetrySelectedStep } from "./telemetryStepDetail.logic";
import {
  TELEMETRY_BG_CLASS,
  TELEMETRY_TEXT_CLASS,
  TELEMETRY_TIMING_CATEGORY,
  TELEMETRY_TOKEN_CATEGORY,
  TELEMETRY_TOOL_BUCKET_CATEGORY,
  type TelemetryCategoryToken,
} from "./telemetryTokens";

interface TelemetryOverviewTabProps {
  readonly viewModel: ComposerTelemetryDialogModel;
  readonly onInspectStep?: ((step: TelemetrySelectedStep) => void) | undefined;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
}

function tokenRowLabel(id: TokenBreakdownRow["id"], gt: ReturnType<typeof useGT>): string {
  switch (id) {
    case "cached_input":
      return gt("Cached");
    case "cache_creation":
      return gt("Cache write");
    case "uncached_input":
      return gt("Uncached");
    case "output":
      return gt("Output");
    case "main_thread":
      return gt("Main thread");
    case "subagents":
      return gt("Subagents");
  }
}

function resolveTokenColor(id: TokenBreakdownRow["id"]): TelemetryCategoryToken {
  if (
    id === "cached_input" ||
    id === "cache_creation" ||
    id === "uncached_input" ||
    id === "output"
  ) {
    return TELEMETRY_TOKEN_CATEGORY[id];
  }
  return "blue";
}

export function TelemetryOverviewTab({
  viewModel,
  onInspectStep,
  onJumpToTarget,
}: TelemetryOverviewTabProps) {
  const gt = useGT();
  const messages = useMessages();
  const [topMode, setTopMode] = useState<"slowest" | "tokens">("slowest");

  const { tokenBreakdown, timing, turnTrends, topSlowSteps, topTokenSteps } = viewModel;
  const outputMs = Math.max(0, timing.outputMs ?? 0);
  const toolMs = Math.max(0, timing.toolMs ?? 0);
  const otherMs = Math.max(0, timing.otherMs ?? 0);
  const unattributedMs = Math.max(0, timing.unattributedMs ?? 0);
  const totalTimingMs = outputMs + toolMs + otherMs + unattributedMs;

  const tokenSegments: readonly TelemetryStackedSegment[] = tokenBreakdown.rows.map((row) => {
    const label = tokenRowLabel(row.id, gt);
    const pct = Math.round(row.percent);
    return {
      id: row.id,
      percent: row.percent,
      colorToken: resolveTokenColor(row.id),
      inlineText: `${pct}%`,
      ariaSegmentLabel: `${label} ${pct}%`,
    };
  });

  const timingEntries = [
    {
      id: "model",
      label: gt("Model"),
      tooltip: formatSpeedDescription(gt),
      ms: outputMs,
      colorToken: TELEMETRY_TIMING_CATEGORY.model,
    },
    {
      id: "tool",
      label: gt("Tools"),
      tooltip: null,
      ms: toolMs,
      colorToken: TELEMETRY_TIMING_CATEGORY.tool,
    },
    {
      id: "approval",
      label: gt("Wait & sub"),
      tooltip: gt("Approvals & subagents"),
      ms: otherMs,
      colorToken: TELEMETRY_TIMING_CATEGORY.approval,
    },
    {
      id: "other",
      label: gt("Other"),
      tooltip: formatOtherTimeDescription(gt),
      ms: unattributedMs,
      colorToken: TELEMETRY_TIMING_CATEGORY.other,
    },
  ].filter((entry) => entry.id !== "other" || entry.ms > 0);

  const timingSegments: readonly TelemetryStackedSegment[] = timingEntries.map((entry) => {
    const percent = totalTimingMs > 0 ? (entry.ms / totalTimingMs) * 100 : 0;
    const pct = Math.round(percent);
    return {
      id: entry.id,
      percent,
      colorToken: entry.colorToken,
      inlineText: `${pct}%`,
      ariaSegmentLabel: `${entry.label} ${pct}%`,
    };
  });

  const hasTokens = tokenBreakdown.totalTokens > 0;
  const hasTiming = totalTimingMs > 0;
  const hasTrends = turnTrends.length >= 2;
  const hasTopSteps = topSlowSteps.length > 0 || topTokenSteps.length > 0;
  const activeSteps = topMode === "slowest" ? topSlowSteps : topTokenSteps;

  if (!hasTokens && !hasTiming && !hasTrends && !hasTopSteps) {
    return <p className="py-6 text-xs text-text-muted">{gt("No turn activity recorded yet")}</p>;
  }

  return (
    <div className="divide-y divide-hairline">
      {hasTokens ? (
        <section data-slot="telemetry-token-composition" className="space-y-2.5 py-4 first:pt-1">
          <div className="flex items-center justify-between gap-2 text-xs">
            <h3 className="font-medium text-text-primary">{gt("Token composition")}</h3>
            <Tooltip>
              <TooltipTrigger
                render={
                  <span
                    tabIndex={0}
                    className="cursor-default rounded-sm font-medium tabular-nums text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                  />
                }
              >
                {gt("{total} total", {
                  total: formatCompactTokenCount(tokenBreakdown.totalTokens),
                })}
              </TooltipTrigger>
              <TooltipPopup side="top">
                <span className="text-2xs tabular-nums">
                  {tokenBreakdown.totalTokens.toLocaleString()}
                </span>
              </TooltipPopup>
            </Tooltip>
          </div>
          <StackedBar
            segments={tokenSegments}
            variant="labeled"
            ariaLabel={gt("Token composition")}
          />
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs tabular-nums text-text-muted">
            {tokenBreakdown.rows.map((row) => {
              const colorToken = resolveTokenColor(row.id);
              return (
                <Tooltip key={row.id}>
                  <TooltipTrigger
                    render={
                      <span
                        tabIndex={0}
                        className="inline-flex cursor-default items-center gap-1.5 rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                      />
                    }
                  >
                    <span
                      aria-hidden="true"
                      className={cn("size-2 shrink-0 rounded-full", TELEMETRY_BG_CLASS[colorToken])}
                    />
                    <span>{tokenRowLabel(row.id, gt)}</span>
                    <span className="font-medium text-text-primary">
                      {formatCompactTokenCount(row.tokens)}
                    </span>
                  </TooltipTrigger>
                  <TooltipPopup side="top">
                    <span className="text-2xs tabular-nums">{row.tokens.toLocaleString()}</span>
                  </TooltipPopup>
                </Tooltip>
              );
            })}
          </div>
        </section>
      ) : null}

      {hasTiming ? (
        <section data-slot="telemetry-time-breakdown" className="space-y-2.5 py-4 first:pt-1">
          <div className="flex items-center justify-between gap-2 text-xs">
            <h3 className="font-medium text-text-primary">{gt("Time breakdown")}</h3>
            <span className="font-medium tabular-nums text-text-primary">
              {formatCompactDuration(totalTimingMs, messages)}
            </span>
          </div>
          <StackedBar
            segments={timingSegments}
            variant="labeled"
            ariaLabel={gt("Time breakdown")}
          />
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs tabular-nums text-text-muted">
            {timingEntries.map((entry) => {
              const content = (
                <>
                  <span
                    aria-hidden="true"
                    className={cn(
                      "size-2 shrink-0 rounded-full",
                      TELEMETRY_BG_CLASS[entry.colorToken],
                    )}
                  />
                  <span>{entry.label}</span>
                  <span className="font-medium text-text-primary">
                    {formatCompactDuration(entry.ms, messages)}
                  </span>
                </>
              );
              return entry.tooltip ? (
                <Tooltip key={entry.id}>
                  <TooltipTrigger
                    render={
                      <span
                        tabIndex={0}
                        className="inline-flex cursor-default items-center gap-1.5 rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                      />
                    }
                  >
                    {content}
                  </TooltipTrigger>
                  <TooltipPopup side="top">{entry.tooltip}</TooltipPopup>
                </Tooltip>
              ) : (
                <span key={entry.id} className="inline-flex items-center gap-1.5">
                  {content}
                </span>
              );
            })}
          </div>
        </section>
      ) : null}

      {hasTrends ? (
        <TelemetryTurnTrendsChart turnTrends={turnTrends} onJumpToTarget={onJumpToTarget} />
      ) : null}

      {hasTopSteps ? (
        <section data-slot="telemetry-top-steps" className="space-y-2.5 py-4 first:pt-1">
          <div className="flex items-center justify-between gap-2">
            <h3 className="text-xs font-medium text-text-primary">{gt("Top 5 steps")}</h3>
            <div className="inline-flex items-center rounded-md bg-track p-0.5 text-2xs">
              <button
                type="button"
                aria-pressed={topMode === "slowest"}
                onClick={() => setTopMode("slowest")}
                className={cn(
                  "cursor-pointer rounded-sm px-2 py-0.5 transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                  topMode === "slowest"
                    ? "bg-float-pill font-medium text-text-primary"
                    : "text-text-muted hover:text-text-primary",
                )}
              >
                {gt("Slowest")}
              </button>
              <button
                type="button"
                aria-pressed={topMode === "tokens"}
                onClick={() => setTopMode("tokens")}
                className={cn(
                  "cursor-pointer rounded-sm px-2 py-0.5 transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                  topMode === "tokens"
                    ? "bg-float-pill font-medium text-text-primary"
                    : "text-text-muted hover:text-text-primary",
                )}
              >
                {gt("Most tokens")}
              </button>
            </div>
          </div>
          <ul className="space-y-1.5">
            {activeSteps.slice(0, 5).map((step) => {
              const canInspect = onInspectStep !== undefined;
              const canJump =
                onJumpToTarget !== undefined && isJumpTargetActionable(step.jumpTarget);
              const canClick = canInspect || canJump;
              const bucketToken = TELEMETRY_TOOL_BUCKET_CATEGORY[step.bucketId] ?? "blue";
              const barWidth = Math.min(
                100,
                Math.max(0, Number.isFinite(step.sharePercent) ? step.sharePercent : 0),
              );
              const valueLabel =
                topMode === "slowest"
                  ? formatCompactDuration(step.durationMs, messages)
                  : step.estimatedTokens > 0
                    ? `${step.omitted ? "\u2265~" : "~"}${formatCompactTokenCount(step.estimatedTokens)}`
                    : UNAVAILABLE_DASH;
              const handleStepClick = () => {
                if (onInspectStep) {
                  onInspectStep({
                    itemId: step.itemId,
                    stepOrdinal: step.stepOrdinal,
                    turnOrdinal: step.turnOrdinal,
                    bucketId: step.bucketId,
                    toolName: step.toolName,
                    label: step.detailLabel || step.toolName,
                    durationMs: step.durationMs,
                    estimatedTokens: step.estimatedTokens,
                    failed: step.failed,
                    exitCode: step.exitCode ?? null,
                    omitted: step.omitted === true,
                    jumpTarget: step.jumpTarget,
                  });
                  return;
                }
                if (canJump) onJumpToTarget(step.jumpTarget);
              };
              const content = (
                <span className="flex w-full flex-col gap-1">
                  <span className="flex w-full items-center gap-2 text-xs tabular-nums">
                    <span className="w-7 shrink-0 text-3xs tabular-nums text-text-faint">
                      {`#${step.stepOrdinal}`}
                    </span>
                    {step.failed ? (
                      <AlertCircleIcon
                        aria-hidden="true"
                        className={cn("size-3 shrink-0", TELEMETRY_TEXT_CLASS.error)}
                      />
                    ) : null}
                    <span
                      className={cn(
                        "min-w-0 flex-1 truncate",
                        step.failed
                          ? cn("font-medium", TELEMETRY_TEXT_CLASS.error)
                          : "text-text-primary",
                      )}
                    >
                      {step.detailLabel || step.toolName}
                    </span>
                    <span className="shrink-0 font-medium text-text-secondary">{valueLabel}</span>
                  </span>
                  <span className="block h-1.5 w-full overflow-hidden rounded-full bg-telemetry-track">
                    {barWidth > 0 ? (
                      <span
                        className={cn("block h-full rounded-full", TELEMETRY_BG_CLASS[bucketToken])}
                        style={{ width: `${barWidth.toFixed(1)}%` }}
                      />
                    ) : null}
                  </span>
                </span>
              );
              return (
                <li key={step.itemId}>
                  {canClick ? (
                    <button
                      type="button"
                      onClick={handleStepClick}
                      className="flex w-full cursor-pointer items-center rounded-md px-1.5 py-1 text-left transition-colors hover:bg-track/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                    >
                      {content}
                    </button>
                  ) : (
                    <div className="px-1.5 py-1">{content}</div>
                  )}
                </li>
              );
            })}
          </ul>
        </section>
      ) : null}
    </div>
  );
}
