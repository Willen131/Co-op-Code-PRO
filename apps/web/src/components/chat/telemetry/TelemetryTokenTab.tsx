import { formatUsd } from "@coop-code/shared/usageFormat";
import { useGT, useLocale } from "gt-react";
import {
  ArrowDownToLineIcon,
  ArrowRightIcon,
  ArrowUpFromLineIcon,
  DatabaseIcon,
  InfoIcon,
} from "lucide-react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import { formatCompactTokenCount, type ComposerTelemetryModel } from "../composerTelemetry.logic";
import type { ComposerTelemetryDialogModel } from "../composerTelemetryDialog.logic";
import { RingGauge } from "./TelemetryRingGauge";
import { StackedBar, type TelemetryStackedSegment } from "./TelemetryStackedBar";
import { formatReportedCost, UNAVAILABLE_DASH } from "./telemetryFormat";
import {
  getContextThresholdTone,
  TELEMETRY_BG_CLASS,
  TELEMETRY_OWNERSHIP_CATEGORY,
  TELEMETRY_SURFACE_CLASS,
  TELEMETRY_TEXT_CLASS,
  type TelemetryStatusTone,
} from "./telemetryTokens";

interface TelemetryTokenTabProps {
  readonly viewModel: ComposerTelemetryDialogModel;
  readonly model: ComposerTelemetryModel;
}

function mapUsageTone(tone: "normal" | "warning" | "critical"): TelemetryStatusTone {
  if (tone === "critical") return "error";
  if (tone === "warning") return "warning";
  return "healthy";
}

function ContextWindowSection({
  context,
  latestCompaction,
  compactionUsage,
}: {
  readonly context: ComposerTelemetryDialogModel["context"];
  readonly latestCompaction: ComposerTelemetryDialogModel["compaction"]["latest"];
  readonly compactionUsage: ComposerTelemetryDialogModel["compaction"]["usage"] | undefined;
}) {
  const gt = useGT();
  const gaugeValue = context.hasWindow ? context.percent : null;
  const gaugeTone = getContextThresholdTone(gaugeValue);
  const infoCaption = context.isCompactedPending
    ? context.description.pendingLimitCaption
    : (context.description.caption ?? context.description.windowLabel);
  const hasInfo = infoCaption !== null || context.description.tooltip !== null;

  const centerSublabel =
    context.hasWindow && context.usedTokens !== null
      ? `${context.estimated ? "≈" : ""}${formatCompactTokenCount(context.usedTokens)} / ${formatCompactTokenCount(context.compactBudgetTokens)}`
      : context.hasUsedOnly && context.usedTokens !== null
        ? `${context.estimated ? "≈" : ""}${formatCompactTokenCount(context.usedTokens)}`
        : context.isCompactedPending
          ? context.compactBudgetTokens > 0
            ? `${gt("Compacted")} / ${formatCompactTokenCount(context.compactBudgetTokens)}`
            : gt("Compacted")
          : undefined;

  const hasCompactionDiff =
    latestCompaction !== null &&
    latestCompaction.beforeTokenCount !== null &&
    latestCompaction.afterTokenCount !== null;

  return (
    <section data-slot="telemetry-context-window" className="space-y-3 py-4 first:pt-1">
      <div className="flex items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-1.5">
          <h3 className="font-medium text-text-primary">{gt("Context window")}</h3>
          {hasInfo ? (
            <Tooltip>
              <TooltipTrigger
                render={
                  <button
                    type="button"
                    aria-label={gt("Context budget info")}
                    className="inline-flex size-5 items-center justify-center rounded-md text-text-muted transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                  />
                }
              >
                <InfoIcon className="size-3.5" aria-hidden="true" />
              </TooltipTrigger>
              <TooltipPopup side="top">
                <div className="max-w-72 space-y-1 text-2xs leading-relaxed">
                  {infoCaption !== null ? <p className="font-medium">{infoCaption}</p> : null}
                  {context.description.tooltip !== null ? (
                    <p className="text-text-muted">{context.description.tooltip}</p>
                  ) : null}
                </div>
              </TooltipPopup>
            </Tooltip>
          ) : null}
        </div>
      </div>

      <div className="flex flex-col items-center gap-4 sm:flex-row sm:items-center">
        <RingGauge
          variant="semi"
          size={156}
          strokeWidth={11}
          value={gaugeValue}
          tone={gaugeTone}
          ariaLabel={gt("Context window")}
          centerLabel={
            <span
              className={cn(
                "text-xl font-semibold tabular-nums",
                gaugeValue !== null ? TELEMETRY_TEXT_CLASS[gaugeTone] : "text-text-muted",
              )}
            >
              {gaugeValue !== null ? `${context.percent}%` : UNAVAILABLE_DASH}
            </span>
          }
          centerSublabel={
            centerSublabel !== undefined ? (
              <span className="text-2xs tabular-nums text-text-muted">{centerSublabel}</span>
            ) : undefined
          }
        />

        <div className="w-full min-w-0 flex-1 space-y-2">
          {context.hasWindow ? (
            <div className="flex flex-wrap items-baseline justify-between gap-2 rounded-lg bg-telemetry-tile px-3 py-2 text-xs tabular-nums">
              <span className="text-text-muted">{gt("Remaining")}</span>
              <Tooltip>
                <TooltipTrigger
                  render={
                    <span
                      tabIndex={0}
                      className={cn(
                        "cursor-default rounded-sm font-medium focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                        context.hasReachedCompactBudget
                          ? TELEMETRY_TEXT_CLASS[gaugeTone]
                          : "text-text-primary",
                      )}
                    />
                  }
                >
                  {`${formatCompactTokenCount(context.availableTokens)} (${context.availablePercent}%)`}
                </TooltipTrigger>
                <TooltipPopup side="top">
                  <span className="text-2xs tabular-nums">
                    {context.availableTokens.toLocaleString()}
                  </span>
                </TooltipPopup>
              </Tooltip>
            </div>
          ) : context.isCompactedPending ? (
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-telemetry-tile px-3 py-2 text-2xs tabular-nums text-text-muted">
              <span>{gt("Context usage updates after the next reply.")}</span>
              {context.beforeTokenCount !== null ? (
                <span className="font-medium text-text-primary">
                  {gt("Before {before}", {
                    before: formatCompactTokenCount(context.beforeTokenCount),
                  })}
                </span>
              ) : null}
            </div>
          ) : (
            <p className="text-xs text-text-muted">{gt("Context window size unavailable")}</p>
          )}

          {hasCompactionDiff ? (
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-telemetry-tile px-3 py-2 text-xs tabular-nums">
              <span className="text-text-muted">{gt("Latest compaction")}</span>
              <span className="inline-flex items-center gap-1.5">
                <span className="inline-flex items-center gap-1 font-medium text-text-primary">
                  <span>{formatCompactTokenCount(latestCompaction.beforeTokenCount!)}</span>
                  <ArrowRightIcon aria-hidden="true" className="size-3 text-text-faint" />
                  <span>{formatCompactTokenCount(latestCompaction.afterTokenCount!)}</span>
                </span>
                {latestCompaction.savedPercentLabel ? (
                  <span
                    className={cn(
                      "inline-flex items-center rounded-full px-1.5 py-0.5 text-3xs font-semibold tabular-nums",
                      TELEMETRY_SURFACE_CLASS.healthy,
                      TELEMETRY_TEXT_CLASS.healthy,
                    )}
                  >
                    {`-${latestCompaction.savedPercentLabel}`}
                  </span>
                ) : null}
              </span>
            </div>
          ) : null}

          {compactionUsage != null ? (
            <div
              data-slot="telemetry-compaction-usage"
              className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-telemetry-tile px-3 py-2 text-2xs tabular-nums"
            >
              <span className="text-text-muted">{gt("Compactions")}</span>
              <span className="flex flex-wrap items-center gap-2 text-text-primary">
                <span>{`${gt("Input")} ${formatCompactTokenCount(compactionUsage.inputTokens)}`}</span>
                {compactionUsage.cachedInputTokens > 0 ? (
                  <span className="text-text-muted">
                    {`${gt("Cached")} ${formatCompactTokenCount(compactionUsage.cachedInputTokens)}`}
                  </span>
                ) : null}
                <span>{`${gt("Output")} ${formatCompactTokenCount(compactionUsage.outputTokens)}`}</span>
              </span>
            </div>
          ) : null}

          {context.hasWindow && context.description.overshootNotice !== null ? (
            <p
              className={cn(
                "min-w-0 break-words wrap-anywhere text-2xs font-medium sm:truncate",
                TELEMETRY_TEXT_CLASS.warning,
              )}
            >
              {context.description.overshootNotice}
            </p>
          ) : null}
        </div>
      </div>
    </section>
  );
}

export function TelemetryTokenTab({ viewModel, model }: TelemetryTokenTabProps) {
  const gt = useGT();
  const locale = useLocale();
  const { context, compaction, tokenBreakdown, cost, usageLimits } = viewModel;

  const hasReportedCost =
    cost.reported != null && Number.isFinite(cost.reported.amount) && cost.reported.amount >= 0;
  const hasEstimatedCost =
    !hasReportedCost &&
    cost.estimatedCostUsd !== null &&
    Number.isFinite(cost.estimatedCostUsd) &&
    cost.estimatedCostUsd > 0;
  const primaryCost = hasReportedCost
    ? formatReportedCost(cost.reported!, locale)
    : hasEstimatedCost
      ? formatUsd(cost.estimatedCostUsd!, locale)
      : null;
  const costCaption = hasReportedCost ? gt("Reported") : hasEstimatedCost ? gt("Estimated") : null;
  const cacheSavingsLabel =
    cost.cacheSavingsUsd !== null && cost.cacheSavingsUsd > 0
      ? formatUsd(cost.cacheSavingsUsd, locale)
      : null;

  const ownershipSegments: readonly TelemetryStackedSegment[] = tokenBreakdown.ownershipRows.map(
    (row) => {
      const colorToken =
        row.id === "subagents"
          ? TELEMETRY_OWNERSHIP_CATEGORY.subagents
          : TELEMETRY_OWNERSHIP_CATEGORY.main_thread;
      const label = row.id === "subagents" ? gt("Subagents") : gt("Main thread");
      const pct = Math.round(row.percent);
      return {
        id: row.id,
        percent: row.percent,
        colorToken,
        inlineText: `${pct}%`,
        ariaSegmentLabel: `${label} ${pct}%`,
      };
    },
  );

  const exactTotalTiles = [
    {
      id: "input",
      label: gt("Input"),
      tokens: model.totalInputTokens,
      colorToken: "uncached" as const,
      Icon: ArrowDownToLineIcon,
    },
    {
      id: "cached",
      label: gt("Cached"),
      tokens: model.totalCachedInputTokens,
      colorToken: "cached" as const,
      Icon: DatabaseIcon,
    },
    ...(model.totalCacheCreationTokens > 0
      ? [
          {
            id: "cache_creation",
            label: gt("Cache write"),
            tokens: model.totalCacheCreationTokens,
            colorToken: "blue" as const,
            Icon: DatabaseIcon,
          },
        ]
      : []),
    {
      id: "output",
      label: gt("Output"),
      tokens: model.totalOutputTokens,
      colorToken: "output" as const,
      Icon: ArrowUpFromLineIcon,
    },
  ];

  return (
    <div data-slot="telemetry-token-tab" className="divide-y divide-hairline">
      <ContextWindowSection
        context={context}
        latestCompaction={compaction.latest}
        compactionUsage={compaction.usage}
      />

      {tokenBreakdown.ownershipRows.length > 0 ? (
        <section data-slot="telemetry-ownership-split" className="space-y-2.5 py-4">
          <h3 className="text-xs font-medium text-text-primary">
            {gt("Main thread vs subagents")}
          </h3>
          <StackedBar
            segments={ownershipSegments}
            variant="labeled"
            ariaLabel={gt("Main thread vs subagents")}
          />
          <div className="flex flex-wrap items-center gap-x-5 gap-y-1 text-xs tabular-nums text-text-muted">
            {tokenBreakdown.ownershipRows.map((row) => {
              const colorToken =
                row.id === "subagents"
                  ? TELEMETRY_OWNERSHIP_CATEGORY.subagents
                  : TELEMETRY_OWNERSHIP_CATEGORY.main_thread;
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
                    <span>{row.id === "subagents" ? gt("Subagents") : gt("Main thread")}</span>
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

      <section data-slot="telemetry-exact-totals" className="py-4">
        <div
          className={cn(
            "grid gap-2",
            exactTotalTiles.length === 4
              ? "grid-cols-2 sm:grid-cols-4"
              : "grid-cols-2 sm:grid-cols-3",
          )}
        >
          {exactTotalTiles.map(({ id, label, tokens, colorToken, Icon }) => (
            <Tooltip key={id}>
              <TooltipTrigger
                render={
                  <div
                    tabIndex={0}
                    className="flex min-w-0 cursor-default items-stretch gap-2.5 rounded-lg bg-telemetry-tile p-3 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                  />
                }
              >
                <span
                  aria-hidden="true"
                  className={cn("w-1 shrink-0 rounded-full", TELEMETRY_BG_CLASS[colorToken])}
                />
                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex items-center gap-1.5 text-2xs text-text-muted">
                    <Icon
                      aria-hidden="true"
                      className={cn("size-3 shrink-0", TELEMETRY_TEXT_CLASS[colorToken])}
                    />
                    <span className="min-w-0 break-words sm:truncate">{label}</span>
                  </div>
                  <div className="break-words text-base font-semibold leading-none tabular-nums text-text-primary">
                    {formatCompactTokenCount(tokens)}
                  </div>
                </div>
              </TooltipTrigger>
              <TooltipPopup side="top">
                <span className="text-2xs tabular-nums">{tokens.toLocaleString()}</span>
              </TooltipPopup>
            </Tooltip>
          ))}
        </div>
      </section>

      {viewModel.costAndQuotaHasData ? (
        <section data-slot="telemetry-cost-quota" className="space-y-2.5 py-4">
          <h3 className="text-xs font-medium text-text-primary">{gt("Cost & quota")}</h3>
          <div className="space-y-3">
            {primaryCost !== null || cacheSavingsLabel !== null ? (
              <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs tabular-nums">
                {primaryCost !== null ? (
                  <div className="flex items-baseline gap-2">
                    <span className="text-base font-medium text-text-primary">
                      {cost.isPartial ? "\u2265 " : ""}
                      {primaryCost}
                    </span>
                    {costCaption ? (
                      <span className="text-2xs text-text-muted">{costCaption}</span>
                    ) : null}
                  </div>
                ) : (
                  <span />
                )}
                {cacheSavingsLabel ? (
                  <span className={cn("text-2xs", TELEMETRY_TEXT_CLASS.healthy)}>
                    {gt("Saved {amount} from cache", { amount: cacheSavingsLabel })}
                  </span>
                ) : null}
              </div>
            ) : null}

            {usageLimits.cards.length > 0 ? (
              <ul className="divide-y divide-hairline">
                {usageLimits.cards.map((card) => {
                  const statusTone = mapUsageTone(card.tone);
                  return (
                    <li key={card.key} className="space-y-1 py-2 first:pt-0 last:pb-0">
                      <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1 text-xs tabular-nums">
                        <span className="min-w-0 break-words wrap-anywhere text-text-secondary sm:truncate">
                          {card.showProviderLabel
                            ? `${card.providerLabel} · ${card.windowLabel}`
                            : card.windowLabel}
                        </span>
                        <span className="flex shrink-0 flex-wrap items-center gap-2">
                          {card.resetsLabel ? (
                            <span className="text-2xs text-text-muted">{card.resetsLabel}</span>
                          ) : null}
                          <span className={cn("font-medium", TELEMETRY_TEXT_CLASS[statusTone])}>
                            {gt("{percent}% left", { percent: Math.round(card.remainingPercent) })}
                          </span>
                        </span>
                      </div>
                      <div className="h-1.5 w-full overflow-hidden rounded-full bg-telemetry-track">
                        <div
                          className={cn("h-full rounded-full", TELEMETRY_BG_CLASS[statusTone])}
                          style={{
                            width: `${Math.min(100, Math.max(0, card.remainingPercent)).toFixed(1)}%`,
                          }}
                        />
                      </div>
                    </li>
                  );
                })}
              </ul>
            ) : usageLimits.unavailableMessage ? (
              <p className="break-words wrap-anywhere text-2xs text-text-muted">
                {usageLimits.unavailableMessage}
              </p>
            ) : null}
          </div>
        </section>
      ) : null}
    </div>
  );
}
