import type { ThreadTokenUsageSnapshot } from "@coop-code/contracts";

import {
  CONTEXT_USAGE_COLOR_NORMAL,
  CONTEXT_USAGE_COLOR_WARNING,
  computeContextUsagePill,
} from "./ContextUsageMiniPill";
import { formatCompactTokenCount } from "./composerTelemetry.logic";
import { buildActivity } from "./telemetry/telemetryActivity";
import type {
  ComposerTelemetryDialogLogicInput,
  ComposerTelemetryDialogModel,
  TelemetryDialogBaseModel,
  TelemetryMetricStripModel,
  TokenBreakdownRow,
} from "./telemetry/telemetryDialogTypes";
import { buildUsageLimitCards } from "./telemetry/telemetryQuota";
import { toPercent } from "./telemetry/telemetryTime";
import {
  describeThreadContextBudget,
  resolveThreadContextBudget,
} from "./threadDetailsContext.logic";

export type {
  ComposerTelemetryDialogLogicInput,
  ComposerTelemetryDialogModel,
  ComposerTelemetryDialogViewModel,
  ComposerTelemetryViewModel,
  LatestCompactionSummary,
  TelemetryActiveActionKind,
  TelemetryAnomaly,
  TelemetryAnomalyKind,
  TelemetryChangedFileRow,
  TelemetryCompactionRow,
  TelemetryCompactionUsage,
  TelemetryDialogContextWindow,
  TelemetryDialogTurnItem,
  TelemetryHeaderModel,
  TelemetryHeaderStatusKind,
  TelemetryJumpTarget,
  TelemetryMetricStripModel,
  TelemetryScopeKind,
  TelemetrySkillRow,
  TelemetrySubagentRow,
  TelemetrySubagentStatusBucket,
  TelemetryTabId,
  TelemetryToolBucketId,
  TelemetryToolCallRow,
  TelemetryToolObject,
  TelemetryToolStats,
  TelemetryTopStepRow,
  TelemetryTurnTrend,
  TokenBreakdownRow,
  ToolDistributionBucket,
  UsageLimitWindowCard,
} from "./telemetry/telemetryDialogTypes";

function deriveDialogBase(input: ComposerTelemetryDialogLogicInput): TelemetryDialogBaseModel {
  const { model } = input;
  const isSubagent = input.isSubagentThread === true;

  const cacheHitRatePercent =
    model.totalInputTokens > 0
      ? toPercent(model.totalCachedInputTokens, model.totalInputTokens)
      : null;
  const cacheHitRateLabel =
    cacheHitRatePercent === null ? null : cacheHitRatePercent.toFixed(1) + "%";

  const usedTokens = input.contextWindow?.usedTokens ?? null;
  const isCompactedPending = usedTokens === null && input.postCompactionPending != null;
  const modelMaxTokens =
    input.contextWindow?.maxTokens ??
    (isCompactedPending ? input.postCompactionPending?.maxTokens : null) ??
    input.modelMaxContextTokens ??
    0;
  const rawCompactAt = isCompactedPending
    ? input.postCompactionPending?.compactsAutomatically === false
      ? null
      : (input.postCompactionPending?.autoCompactThreshold ?? null)
    : input.contextWindow?.compactsAutomatically === false
      ? null
      : (input.contextWindow?.autoCompactThreshold ?? null);
  const rawCompactSource = isCompactedPending
    ? input.postCompactionPending?.autoCompactThresholdSource
    : input.contextWindow?.autoCompactThresholdSource;
  const budget = resolveThreadContextBudget({
    usedTokens,
    modelMaxTokens,
    presetMaxContextTokens: input.presetMaxContextTokens,
    autoCompactThreshold: rawCompactAt,
    autoCompactThresholdSource: rawCompactAt !== null ? rawCompactSource : null,
  });
  const compactContextPill = computeContextUsagePill(usedTokens, budget.compactBudgetTokens);
  const description = describeThreadContextBudget(
    budget,
    usedTokens,
    formatCompactTokenCount,
    input.resolveMessage,
  );

  const cachedInputTokens = Math.min(model.totalCachedInputTokens, model.totalInputTokens);
  const remainingInput = Math.max(0, model.totalInputTokens - cachedInputTokens);
  const cacheCreationTokens = Math.min(model.totalCacheCreationTokens ?? 0, remainingInput);
  const uncachedInputTokens = Math.max(0, remainingInput - cacheCreationTokens);
  const outputTokens = model.totalOutputTokens;
  const totalTokens = model.totalTokens;

  const makeRow = (
    id: TokenBreakdownRow["id"],
    tokens: number,
    color: string,
  ): TokenBreakdownRow => {
    const percent = toPercent(tokens, totalTokens);
    return {
      id,
      tokens,
      percent,
      percentLabel: `${percent.toFixed(1)}%`,
      color,
    };
  };

  const breakdownRows: readonly TokenBreakdownRow[] = [
    makeRow("cached_input", cachedInputTokens, "var(--info)"),
    ...(cacheCreationTokens > 0
      ? [makeRow("cache_creation", cacheCreationTokens, "var(--telemetry-cat-blue)")]
      : []),
    makeRow("uncached_input", uncachedInputTokens, "var(--warning)"),
    makeRow("output", outputTokens, "var(--text-secondary)"),
  ];

  const showSubagentSplit = !isSubagent && model.subagentTokens > 0;
  const ownershipRows: readonly TokenBreakdownRow[] = showSubagentSplit
    ? [
        makeRow("main_thread", model.selfTokens, CONTEXT_USAGE_COLOR_NORMAL),
        makeRow("subagents", model.subagentTokens, CONTEXT_USAGE_COLOR_WARNING),
      ]
    : [];

  const usageLimits = buildUsageLimitCards({
    allowUsageLimits: input.allowUsageLimits,
    activeProviderInstanceId: input.activeProviderInstanceId,
    providers: input.providers ?? [],
    sources: input.usageLimitSources ?? [],
    now: input.now,
    resolveMessage: input.resolveMessage,
  });

  return {
    cacheHitRateLabel,
    cacheHitRatePercent,
    context: {
      hasWindow: compactContextPill.hasRatio,
      estimated: input.contextWindow?.estimated === true,
      hasUsedOnly:
        !compactContextPill.hasRatio &&
        typeof usedTokens === "number" &&
        Number.isFinite(usedTokens) &&
        usedTokens > 0,
      isCompactedPending,
      beforeTokenCount: isCompactedPending
        ? (input.postCompactionPending?.beforeTokenCount ?? null)
        : null,
      usedTokens,
      maxTokens: budget.effectiveMaxTokens,
      modelMaxTokens: budget.modelMaxTokens,
      presetCap: budget.presetCap,
      usesPresetCap: budget.usesPresetCap,
      compactBudgetTokens: budget.compactBudgetTokens,
      ratio: compactContextPill.ratio,
      percent: budget.usedPercent,
      precisePercentLabel: `${(compactContextPill.ratio * 100).toFixed(1)}%`,
      tone: compactContextPill.tone,
      fillColor: compactContextPill.fillColor,
      availableTokens: budget.space.available,
      availablePercent: budget.availablePercent,
      hasReachedCompactBudget: budget.hasReachedCompactBudget,
      hasReachedAutoCompact: budget.hasReachedAutoCompact,
      effectiveCompactAt: budget.effectiveCompactAt,
      autoCompactThresholdSource: budget.autoCompactThresholdSource,
      autoCompactSourceLabel: description.sourceLabel,
      description,
    },
    tokenBreakdown: {
      totalTokens,
      rows: breakdownRows,
      showSubagentSplit,
      ownershipRows,
    },
    usageLimits,
  };
}

export function deriveComposerTelemetryDialogModel(
  input: ComposerTelemetryDialogLogicInput,
): ComposerTelemetryDialogModel {
  const { cacheHitRatePercent, ...base } = deriveDialogBase(input);
  const { totalDurationMs, recentSpeedSeries, turnsReportedCostUsd, missingReport, ...activity } =
    buildActivity(input);
  const { outputMs, toolMs, otherMs, unattributedMs } = activity.timing;
  const segments: [TelemetryMetricStripModel["timingSegments"][number]["id"], number][] = [
    ["model", outputMs ?? 0],
    ["tool", toolMs ?? 0],
    ["approval", otherMs ?? 0],
  ];
  if (unattributedMs) segments.push(["other", unattributedMs]);
  const total = totalDurationMs ?? segments.reduce((sum, [, ms]) => sum + ms, 0);
  const rawWindowCost = input.contextWindow?.cost ?? null;
  const validWindowCost =
    rawWindowCost != null &&
    Number.isFinite(rawWindowCost.amount) &&
    rawWindowCost.amount >= 0 &&
    rawWindowCost.currency.trim().length > 0
      ? rawWindowCost
      : null;
  const mergedReportedCost: ThreadTokenUsageSnapshot["cost"] | null =
    validWindowCost !== null
      ? validWindowCost.currency.trim().toUpperCase() === "USD" &&
        turnsReportedCostUsd !== null &&
        turnsReportedCostUsd > validWindowCost.amount
        ? { amount: turnsReportedCostUsd, currency: validWindowCost.currency }
        : validWindowCost
      : turnsReportedCostUsd !== null
        ? { amount: turnsReportedCostUsd, currency: "USD" }
        : null;
  const reported = mergedReportedCost?.amount;
  const partialEstimate =
    input.telemetry?.estimatedCostUsd == null ? input.telemetry?.partialCost : undefined;
  const estimate = input.telemetry?.estimatedCostUsd ?? partialEstimate?.estimatedCostUsd;
  const cacheSavings = input.telemetry?.cacheSavingsUsd ?? partialEstimate?.cacheSavingsUsd;
  // The loaded turns may only provide a lower bound on total spend.
  const partialCost = mergedReportedCost
    ? mergedReportedCost !== validWindowCost && missingReport
    : partialEstimate !== undefined;
  return {
    ...base,
    ...activity,
    costAndQuotaHasData:
      base.usageLimits.cards.length > 0 ||
      (reported != null && Number.isFinite(reported) && reported >= 0) ||
      (estimate != null && Number.isFinite(estimate) && estimate > 0) ||
      (cacheSavings != null && Number.isFinite(cacheSavings) && cacheSavings > 0),
    metricStrip: {
      recentSpeedSeries,
      timingSegments: segments.map(([id, durationMs]) => ({
        id,
        durationMs,
        percent: toPercent(durationMs, total),
      })),
      cacheHitRatePercent,
      turnCount: input.model.turnCount,
      stepCount: input.model.stepCount,
      contextPercent: base.context.hasWindow ? base.context.percent : null,
      isCompactedPending: base.context.isCompactedPending,
      cacheHitRateLabel: base.cacheHitRateLabel,
      tokensPerSecondLabel: input.model.tokensPerSecondLabel,
      averageTtftMs: input.model.averageTtftMs,
      latestTtftMs: input.model.latestTtftMs,
      totalDurationMs,
    },
    cost: {
      reported: mergedReportedCost,
      ...(partialCost ? { isPartial: true } : {}),
      estimatedCostUsd: estimate ?? null,
      cacheSavingsUsd: cacheSavings ?? null,
    },
  };
}
