import type { PostCompactionPendingContext } from "@coop-code/client-runtime/state/context-window";
import {
  canUseMainAgentSnapshot,
  providerTurnTelemetryUsage,
} from "@coop-code/client-runtime/state/orchestration-v2-projection";
import {
  telemetryOutputRate,
  updateOutputTiming,
} from "@coop-code/client-runtime/telemetry-output-rate";
import type {
  AutoCompactThresholdSource,
  OrchestrationV2ProviderTurn,
  OrchestrationV2ProviderTurnTokenUsage,
  OrchestrationV2ThreadTelemetry,
  OrchestrationV2TurnItem,
} from "@coop-code/contracts";

import { computeContextUsagePill } from "./ContextUsageMiniPill";
import { resolveThreadContextBudget } from "./threadDetailsContext.logic";

export { telemetryOutputRate };

type TelemetryTimestamp = OrchestrationV2ProviderTurn["startedAt"] | string | undefined;

type TelemetryProviderTurn = Pick<
  OrchestrationV2ProviderTurn,
  "id" | "status" | "ordinal" | "tokenUsage" | "turnTokenUsage"
> & {
  readonly runId?: string | null | undefined;
  readonly runAttemptId?: string | null | undefined;
  readonly model?: string | null | undefined;
  readonly startedAt?: TelemetryTimestamp;
  readonly completedAt?: TelemetryTimestamp;
};

type TelemetryTurnItem = Pick<OrchestrationV2TurnItem, "type" | "providerTurnId" | "status"> & {
  readonly runId?: string | null | undefined;
};

export interface ComposerTelemetryInput {
  readonly runs?:
    | ReadonlyArray<{
        readonly id: string;
        readonly status: string;
        readonly startedAt?: TelemetryTimestamp;
        readonly completedAt?: TelemetryTimestamp;
        readonly activeAttemptId?: string | null;
        readonly checkpointId?: string | null;
      }>
    | undefined;
  readonly telemetry?: OrchestrationV2ThreadTelemetry | undefined;
  readonly providerTurns?: ReadonlyArray<TelemetryProviderTurn> | undefined;
  readonly turnItems?: ReadonlyArray<TelemetryTurnItem> | undefined;
  readonly liveTokenUsage?: OrchestrationV2ProviderTurnTokenUsage | null | undefined;
  readonly contextWindow?:
    | {
        readonly usedTokens?: number | null | undefined;
        readonly maxTokens?: number | null | undefined;
        readonly autoCompactThreshold?: number | null | undefined;
        readonly autoCompactThresholdSource?: AutoCompactThresholdSource | null | undefined;
        readonly compactsAutomatically?: boolean | null | undefined;
      }
    | null
    | undefined;
  readonly modelMaxContextTokens?: number | null | undefined;
  readonly presetMaxContextTokens?: number | null | undefined;
  readonly postCompactionPending?: PostCompactionPendingContext | null | undefined;
  readonly isSubagentThread?: boolean | undefined;
}

function isActiveStatus(status: string): boolean {
  return (
    status === "idle" ||
    status === "pending" ||
    status === "starting" ||
    status === "running" ||
    status === "waiting"
  );
}

function isActiveTurnStatus(status: string): boolean {
  return (
    status === "pending" || status === "starting" || status === "running" || status === "waiting"
  );
}

function toNonNegativeFinite(value: number | null | undefined): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : 0;
}

export function telemetryTtftMs(value: number | null | undefined): number | null {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

function turnCacheCreationTokens(
  turn: Pick<TelemetryProviderTurn, "turnTokenUsage" | "tokenUsage">,
): number {
  if (turn.turnTokenUsage?.localCommand) return 0;
  const fallback = canUseMainAgentSnapshot(turn.turnTokenUsage) ? turn.tokenUsage : undefined;
  return toNonNegativeFinite(
    turn.turnTokenUsage?.cacheCreationTokens ?? fallback?.cacheCreationTokens,
  );
}

export function formatCompactTokenCount(value: number): string {
  const safe = Math.round(toNonNegativeFinite(value));
  if (safe >= 999_950) {
    return `${(safe / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  }
  if (safe >= 1_000) {
    return `${(safe / 1_000).toFixed(1).replace(/\.0$/, "")}K`;
  }
  return String(safe);
}

export function telemetryScope(
  runs: ComposerTelemetryInput["runs"],
  turns?: ComposerTelemetryInput["providerTurns"],
) {
  const rolledBackRuns = new Set(
    runs?.filter((run) => run.status === "rolled_back").map((run) => run.id),
  );
  const rolledBackTurns = new Set<string>(
    turns
      ?.filter(
        (turn) =>
          turn.status === "rolled_back" || (turn.runId != null && rolledBackRuns.has(turn.runId)),
      )
      .map((turn) => turn.id),
  );
  return (row: {
    readonly runId?: string | null | undefined;
    readonly providerTurnId?: string | null | undefined;
    readonly status?: string;
  }) =>
    row.status !== "rolled_back" &&
    (row.runId == null || !rolledBackRuns.has(row.runId)) &&
    (row.providerTurnId == null || !rolledBackTurns.has(row.providerTurnId));
}

export function deriveComposerTelemetry(input: ComposerTelemetryInput) {
  const turns = input.providerTurns ?? [];
  const retained = telemetryScope(input.runs, turns);
  const items = input.turnItems ?? [];
  const baseTelemetry = input.telemetry;
  const activeTurnIds = new Set<string>();
  const activeTurns: TelemetryProviderTurn[] = [];
  let latestActiveTurn: TelemetryProviderTurn | undefined;
  let completedCount = 0;
  let completedOutput = 0;
  let completedTimedOutput = 0;
  let completedDurationMs = 0;
  let completedCacheCreation = 0;
  let liveUsage = input.liveTokenUsage;
  let loadedCompletedTtftSumMs = 0;
  let loadedCompletedTtftCount = 0;
  let activeTtftSumMs = 0;
  let activeTtftCount = 0;
  let latestTtftMs: number | null = null;
  const observeTtft = (ttftMs: number | null, active: boolean) => {
    if (ttftMs === null) return;
    if (active) {
      activeTtftSumMs += ttftMs;
      activeTtftCount += 1;
    } else {
      loadedCompletedTtftSumMs += ttftMs;
      loadedCompletedTtftCount += 1;
    }
    latestTtftMs = ttftMs;
  };

  for (const turn of turns) {
    if (!retained(turn)) {
      if (
        liveUsage &&
        (liveUsage === turn.tokenUsage ||
          (liveUsage.updatedAt === turn.tokenUsage?.updatedAt &&
            liveUsage.usedTokens === turn.tokenUsage?.usedTokens))
      ) {
        liveUsage = null;
      }
      continue;
    }
    const turnActive = isActiveStatus(turn.status);
    if (!turn.turnTokenUsage?.localCommand) {
      const fallback = canUseMainAgentSnapshot(turn.turnTokenUsage) ? turn.tokenUsage : undefined;
      observeTtft(telemetryTtftMs(turn.turnTokenUsage?.ttftMs ?? fallback?.ttftMs), turnActive);
    }
    if (turnActive) {
      if (isActiveTurnStatus(turn.status)) {
        activeTurnIds.add(turn.id);
        activeTurns.push(turn);
        if (latestActiveTurn === undefined || turn.ordinal >= latestActiveTurn.ordinal) {
          latestActiveTurn = turn;
        }
      }
    } else {
      completedCount += 1;
      const usage = providerTurnTelemetryUsage(turn);
      completedOutput += usage.outputTokens;
      completedTimedOutput += usage.timedOutputTokens;
      completedDurationMs += usage.outputDurationMs;
      completedCacheCreation += turnCacheCreationTokens(turn);
    }
  }

  let activeStepCount = 0;
  let loadedCompletedCompactions = 0;
  for (const item of items) {
    if (!retained(item)) continue;
    if (item.type === "compaction" && item.status === "completed") {
      loadedCompletedCompactions += 1;
    }
    if (item.type === "user_message") continue;
    if (
      (item.providerTurnId !== null && activeTurnIds.has(item.providerTurnId)) ||
      (item.providerTurnId === null && isActiveStatus(item.status))
    ) {
      activeStepCount += 1;
    }
  }

  let deltaInput = 0;
  let deltaCachedInput = 0;
  let deltaCacheCreation = 0;
  let deltaOutput = 0;
  let deltaTimedOutput = 0;
  let deltaDurationMs = 0;
  const addUsage = (
    usage: ReturnType<typeof providerTurnTelemetryUsage>,
    cacheCreationTokens: number,
  ) => {
    deltaInput += usage.inputTokens;
    deltaCachedInput += usage.cachedInputTokens;
    deltaCacheCreation += cacheCreationTokens;
    deltaOutput += usage.outputTokens;
    deltaDurationMs += usage.outputDurationMs;
    deltaTimedOutput += usage.timedOutputTokens;
  };

  if (activeTurns.length > 0) {
    // A parallel turn can own the latest timestamp without having the greatest ordinal.
    const represented =
      liveUsage != null &&
      turns.some(
        ({ tokenUsage }) =>
          tokenUsage === liveUsage ||
          (tokenUsage !== undefined &&
            tokenUsage.updatedAt === liveUsage?.updatedAt &&
            tokenUsage.usedTokens === liveUsage?.usedTokens),
      );
    for (const turn of activeTurns) {
      const mergedLive = turn === latestActiveTurn && !represented && liveUsage ? liveUsage : null;
      const source =
        mergedLive !== null ? { ...turn, tokenUsage: { ...turn.tokenUsage, ...mergedLive } } : turn;
      if (
        mergedLive !== null &&
        canUseMainAgentSnapshot(turn.turnTokenUsage) &&
        turn.turnTokenUsage?.ttftMs == null &&
        turn.tokenUsage?.ttftMs == null
      ) {
        observeTtft(telemetryTtftMs(mergedLive.ttftMs), true);
      }
      addUsage(providerTurnTelemetryUsage(source), turnCacheCreationTokens(source));
    }
  } else if (!completedCount && !baseTelemetry?.turnCount && liveUsage != null) {
    observeTtft(telemetryTtftMs(liveUsage.ttftMs), true);
    addUsage(
      providerTurnTelemetryUsage({ tokenUsage: liveUsage }),
      toNonNegativeFinite(liveUsage.cacheCreationTokens),
    );
  }

  const turnCount = toNonNegativeFinite(baseTelemetry?.turnCount) + activeTurnIds.size;
  const stepCount = toNonNegativeFinite(baseTelemetry?.stepCount) + activeStepCount;
  const fullHistory =
    completedCount > 0 &&
    completedCount === baseTelemetry?.turnCount &&
    completedOutput === baseTelemetry.totalOutputTokens;

  const selfInputTokens = toNonNegativeFinite(baseTelemetry?.totalInputTokens) + deltaInput;
  const selfCachedInputTokens =
    toNonNegativeFinite(baseTelemetry?.totalCachedInputTokens) + deltaCachedInput;
  const selfCacheCreationTokens =
    (baseTelemetry?.totalCacheCreationTokens !== undefined
      ? toNonNegativeFinite(baseTelemetry.totalCacheCreationTokens)
      : fullHistory
        ? completedCacheCreation
        : 0) + deltaCacheCreation;
  const selfOutputTokens = toNonNegativeFinite(baseTelemetry?.totalOutputTokens) + deltaOutput;
  const selfTokens = selfInputTokens + selfOutputTokens;

  const isSubagent = input.isSubagentThread === true;
  const subagentInputTokens = isSubagent
    ? 0
    : toNonNegativeFinite(baseTelemetry?.subagentInputTokens);
  const subagentCachedInputTokens = isSubagent
    ? 0
    : toNonNegativeFinite(baseTelemetry?.subagentCachedInputTokens);
  const subagentCacheCreationTokens = isSubagent
    ? 0
    : toNonNegativeFinite(baseTelemetry?.subagentCacheCreationTokens);
  const subagentOutputTokens = isSubagent
    ? 0
    : toNonNegativeFinite(baseTelemetry?.subagentOutputTokens);
  const subagentTokens = subagentInputTokens + subagentOutputTokens;
  const subagentCount = isSubagent ? 0 : toNonNegativeFinite(baseTelemetry?.subagentCount);

  const totalInputTokens = selfInputTokens + subagentInputTokens;
  const totalCachedInputTokens = selfCachedInputTokens + subagentCachedInputTokens;
  const totalCacheCreationTokens = selfCacheCreationTokens + subagentCacheCreationTokens;
  const totalOutputTokens = selfOutputTokens + subagentOutputTokens;
  const totalTokens = totalInputTokens + totalOutputTokens;

  // A legacy average can look plausible even when one turn was an outlier.
  // Keep the server's full-thread timing when only a page of turns is available.
  const { timedOutputTokens, totalOutputDurationMs } = updateOutputTiming(
    fullHistory
      ? {
          totalOutputTokens: completedOutput,
          timedOutputTokens: completedTimedOutput,
          totalOutputDurationMs: completedDurationMs,
        }
      : baseTelemetry,
    deltaTimedOutput,
    deltaDurationMs,
  );
  const baseTtftCount =
    typeof baseTelemetry?.ttftCount === "number" &&
    Number.isSafeInteger(baseTelemetry.ttftCount) &&
    baseTelemetry.ttftCount > 0
      ? baseTelemetry.ttftCount
      : 0;
  const hasBaseTtft =
    baseTtftCount > 0 &&
    typeof baseTelemetry?.ttftSumMs === "number" &&
    Number.isSafeInteger(baseTelemetry.ttftSumMs) &&
    baseTelemetry.ttftSumMs >= 0;
  const ttftSumMs =
    (hasBaseTtft ? baseTelemetry!.ttftSumMs! : loadedCompletedTtftSumMs) + activeTtftSumMs;
  const ttftCount = (hasBaseTtft ? baseTtftCount : loadedCompletedTtftCount) + activeTtftCount;
  const averageTtftMs = ttftCount > 0 ? Math.round(ttftSumMs / ttftCount) : null;

  const compactionCount = Math.max(
    toNonNegativeFinite(baseTelemetry?.compactionCount),
    loadedCompletedCompactions,
    (baseTelemetry?.latestCompaction && retained(baseTelemetry.latestCompaction)) ||
      input.postCompactionPending
      ? 1
      : 0,
  );

  const showTurnSteps = turnCount > 0 || stepCount > 0;
  const formatted = telemetryOutputRate(timedOutputTokens, totalOutputDurationMs)?.toFixed(1);
  const tokensPerSecondLabel = formatted && formatted !== "0.0" ? formatted : null;

  const totalTokensLabel = totalTokens > 0 ? formatCompactTokenCount(totalTokens) : null;
  const cacheHitRateLabel =
    totalInputTokens > 0 && totalCachedInputTokens > 0
      ? `${Math.min(100, Math.max(0, (Math.min(totalCachedInputTokens, totalInputTokens) / totalInputTokens) * 100)).toFixed(1)}%`
      : null;
  const outputDurationSecondsLabel =
    totalOutputDurationMs > 0 ? `${(totalOutputDurationMs / 1_000).toFixed(1)}s` : null;

  const rawUsedTokens = input.contextWindow?.usedTokens;
  const hasValidUsed =
    typeof rawUsedTokens === "number" && Number.isFinite(rawUsedTokens) && rawUsedTokens >= 0;
  const rawCompactAt =
    input.contextWindow?.compactsAutomatically === false
      ? null
      : (input.contextWindow?.autoCompactThreshold ?? null);
  const budget = resolveThreadContextBudget({
    usedTokens: rawUsedTokens,
    modelMaxTokens: input.contextWindow?.maxTokens ?? input.modelMaxContextTokens ?? 0,
    presetMaxContextTokens: input.presetMaxContextTokens,
    autoCompactThreshold: rawCompactAt,
    autoCompactThresholdSource:
      rawCompactAt !== null ? input.contextWindow?.autoCompactThresholdSource : null,
  });
  const contextPill = computeContextUsagePill(rawUsedTokens, budget.compactBudgetTokens);
  const contextUsage = contextPill.hasRatio
    ? {
        ratio: contextPill.ratio,
        percent: budget.usedPercent,
        label: `${budget.usedPercent}%`,
        precisePercentLabel: `${(contextPill.ratio * 100).toFixed(1)}%`,
        tone: contextPill.tone,
        fillColor: contextPill.fillColor,
        usedTokens: toNonNegativeFinite(rawUsedTokens),
        maxTokens: budget.effectiveMaxTokens,
        budgetTokens: budget.compactBudgetTokens,
        effectiveCompactAt: budget.effectiveCompactAt,
        autoCompactThresholdSource: budget.autoCompactThresholdSource,
        budget,
      }
    : null;
  const contextUsedOnlyTokens =
    !contextPill.hasRatio && hasValidUsed && rawUsedTokens > 0 ? Math.round(rawUsedTokens) : null;
  const contextUsedOnlyLabel =
    contextUsedOnlyTokens !== null ? formatCompactTokenCount(contextUsedOnlyTokens) : null;
  const postCompactionPending =
    contextUsage === null && contextUsedOnlyLabel === null && input.postCompactionPending != null
      ? (() => {
          const pendingCompactAt =
            input.postCompactionPending.compactsAutomatically === false
              ? null
              : input.postCompactionPending.autoCompactThreshold;
          const pendingBudget = resolveThreadContextBudget({
            usedTokens: null,
            modelMaxTokens:
              input.postCompactionPending.maxTokens ?? input.modelMaxContextTokens ?? 0,
            presetMaxContextTokens: input.presetMaxContextTokens,
            autoCompactThreshold: pendingCompactAt,
            autoCompactThresholdSource:
              pendingCompactAt !== null
                ? input.postCompactionPending.autoCompactThresholdSource
                : null,
          });
          return {
            budget: pendingBudget,
            maxTokens:
              pendingBudget.effectiveMaxTokens > 0 ? pendingBudget.effectiveMaxTokens : null,
            budgetTokens:
              pendingBudget.compactBudgetTokens > 0 ? pendingBudget.compactBudgetTokens : null,
            effectiveCompactAt: pendingBudget.effectiveCompactAt,
            autoCompactThresholdSource: pendingBudget.autoCompactThresholdSource,
            beforeTokenCount: input.postCompactionPending.beforeTokenCount,
            compactedAt: input.postCompactionPending.compactedAt,
          };
        })()
      : null;

  const hasSpeedSegment = showTurnSteps || tokensPerSecondLabel !== null;
  const hasUsageSegment = totalTokensLabel !== null || cacheHitRateLabel !== null;
  const hasContextSegment =
    contextUsage !== null || contextUsedOnlyLabel !== null || postCompactionPending !== null;

  return {
    visible: hasSpeedSegment || hasUsageSegment || hasContextSegment || compactionCount > 0,
    turnCount,
    stepCount,
    showTurnSteps,
    tokensPerSecondLabel,
    timedOutputTokens,
    compactionCount,
    selfInputTokens,
    selfCachedInputTokens,
    selfCacheCreationTokens,
    selfOutputTokens,
    selfTokens,
    subagentInputTokens,
    subagentCachedInputTokens,
    subagentCacheCreationTokens,
    subagentOutputTokens,
    subagentTokens,
    subagentCount,
    totalInputTokens,
    totalCachedInputTokens,
    totalCacheCreationTokens,
    totalOutputTokens,
    totalTokens,
    totalTokensLabel,
    cacheHitRateLabel,
    totalOutputDurationMs,
    outputDurationSecondsLabel,
    ttftSumMs,
    ttftCount,
    latestTtftMs,
    averageTtftMs,
    contextUsage,
    contextUsedOnlyTokens,
    contextUsedOnlyLabel,
    postCompactionPending,
  };
}

export type ComposerTelemetryModel = ReturnType<typeof deriveComposerTelemetry>;
