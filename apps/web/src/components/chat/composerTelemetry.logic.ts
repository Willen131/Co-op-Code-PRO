import type { PostCompactionPendingContext } from "@coop-code/client-runtime/state/context-window";
import type {
  AutoCompactThresholdSource,
  OrchestrationV2ProviderTurn,
  OrchestrationV2ProviderTurnTokenUsage,
  OrchestrationV2ThreadTelemetry,
  OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";

import { computeContextUsagePill } from "./ContextUsageMiniPill";
import { resolveThreadContextBudget } from "./threadDetailsContext.logic";

const TOKENS_PER_SECOND_MIN_DURATION_MS = 40;
const TOKENS_PER_SECOND_MIN_OUTPUT_TOKENS = 3;
const TOKENS_PER_SECOND_MAX_RATE = 5_000;

const TOOL_WAITING_ITEM_TYPES = new Set<string>([
  "command_execution",
  "file_change",
  "file_search",
  "web_search",
  "dynamic_tool",
  "subagent",
  "approval_request",
  "user_input_request",
  "secret_request",
  "link_request",
  "compaction",
  "handoff",
]);

type TelemetryTimestamp = OrchestrationV2ProviderTurn["startedAt"] | string | undefined;

type TelemetryProviderTurn = Pick<
  OrchestrationV2ProviderTurn,
  "id" | "status" | "ordinal" | "tokenUsage" | "turnTokenUsage"
> & {
  readonly runId?: string | null | undefined;
  readonly runAttemptId?: string | null | undefined;
  readonly startedAt?: TelemetryTimestamp;
  readonly completedAt?: TelemetryTimestamp;
};

type TelemetryTurnItem = Pick<OrchestrationV2TurnItem, "type" | "providerTurnId" | "status"> & {
  readonly runId?: string | null | undefined;
};

interface TokenUsageDelta {
  readonly inputTokens?: number | undefined;
  readonly cachedInputTokens?: number | undefined;
  readonly outputTokens?: number | undefined;
  readonly outputDurationMs?: number | undefined;
}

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

function selectTurnUsageSource(turn: TelemetryProviderTurn): TokenUsageDelta | undefined {
  return turn.turnTokenUsage?.outputTokens !== undefined ? turn.turnTokenUsage : turn.tokenUsage;
}

function toNonNegativeFinite(value: number | null | undefined): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : 0;
}

function toEpochMillis(value: TelemetryTimestamp): number | null {
  if (value == null) return null;
  if (typeof value === "string") {
    const parsed = Date.parse(value);
    return Number.isFinite(parsed) ? parsed : null;
  }
  const ms = DateTime.toEpochMillis(value);
  return Number.isFinite(ms) ? ms : null;
}

function fallbackTurnDurationMs(
  turn: TelemetryProviderTurn,
  toolWaitingTurnIds: ReadonlySet<string>,
): number {
  if (toolWaitingTurnIds.has(turn.id)) return 0;
  const startedMs = toEpochMillis(turn.startedAt);
  const completedMs = toEpochMillis(turn.completedAt);
  if (startedMs === null || completedMs === null || completedMs <= startedMs) return 0;
  return completedMs - startedMs;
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

export function telemetryScope(runs: ComposerTelemetryInput["runs"]) {
  const rolledBack = new Set(
    runs?.filter((run) => run.status === "rolled_back").map((run) => run.id),
  );
  return (row: { readonly runId?: string | null | undefined; readonly status?: string }) =>
    row.status !== "rolled_back" && (row.runId == null || !rolledBack.has(row.runId));
}

export function telemetryOutputRate(tokens: number, durationMs: number) {
  if (
    durationMs < TOKENS_PER_SECOND_MIN_DURATION_MS ||
    tokens < TOKENS_PER_SECOND_MIN_OUTPUT_TOKENS
  )
    return null;
  const rate = tokens / (durationMs / 1000);
  return rate > 0 && rate < TOKENS_PER_SECOND_MAX_RATE ? rate : null;
}

export function deriveComposerTelemetry(input: ComposerTelemetryInput) {
  const retained = telemetryScope(input.runs);
  const turns = input.providerTurns ?? [];
  const items = input.turnItems ?? [];
  const baseTelemetry = input.telemetry;
  const activeTurnIds = new Set<string>();
  const activeTurns: TelemetryProviderTurn[] = [];
  const completedTurns: TelemetryProviderTurn[] = [];
  let latestActiveTurn: TelemetryProviderTurn | undefined;
  let hasCompletedTurns = toNonNegativeFinite(baseTelemetry?.turnCount) > 0;
  let liveUsage = input.liveTokenUsage;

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
    if (isActiveStatus(turn.status)) {
      if (isActiveTurnStatus(turn.status)) {
        activeTurnIds.add(turn.id);
        activeTurns.push(turn);
        if (latestActiveTurn === undefined || turn.ordinal >= latestActiveTurn.ordinal) {
          latestActiveTurn = turn;
        }
      }
    } else {
      hasCompletedTurns = true;
      completedTurns.push(turn);
    }
  }

  let activeStepCount = 0;
  let loadedCompletedCompactions = 0;
  const toolWaitingTurnIds = new Set<string>();
  for (const item of items) {
    if (!retained(item)) continue;
    if (item.providerTurnId !== null && TOOL_WAITING_ITEM_TYPES.has(item.type)) {
      toolWaitingTurnIds.add(item.providerTurnId);
    }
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
  let deltaOutput = 0;
  let deltaTimedOutput = 0;
  let deltaDurationMs = 0;
  const addUsage = (usage: TokenUsageDelta | null | undefined, turn?: TelemetryProviderTurn) => {
    if (usage == null) return;
    const outputTokens = toNonNegativeFinite(usage.outputTokens);
    deltaInput += toNonNegativeFinite(usage.inputTokens);
    deltaCachedInput += toNonNegativeFinite(usage.cachedInputTokens);
    deltaOutput += outputTokens;
    const explicitDurationMs = toNonNegativeFinite(usage.outputDurationMs);
    const effectiveDurationMs =
      explicitDurationMs > 0
        ? explicitDurationMs
        : turn !== undefined
          ? fallbackTurnDurationMs(turn, toolWaitingTurnIds)
          : 0;
    if (effectiveDurationMs > 0 && outputTokens > 0) {
      deltaDurationMs += effectiveDurationMs;
      deltaTimedOutput += outputTokens;
    }
  };

  // latestProviderTurnTokenUsage may return the prior completed turn before an active turn reports.
  const isLiveFromCompletedTurn =
    liveUsage != null &&
    completedTurns.some(
      (turn) =>
        turn.tokenUsage === liveUsage ||
        (turn.tokenUsage !== undefined &&
          turn.tokenUsage.updatedAt === liveUsage?.updatedAt &&
          turn.tokenUsage.usedTokens === liveUsage?.usedTokens),
    );

  if (activeTurns.length > 0) {
    const effectiveLive = isLiveFromCompletedTurn ? null : (liveUsage ?? null);
    for (const turn of activeTurns) {
      const turnUsage = selectTurnUsageSource(turn);
      if (turn === latestActiveTurn) {
        addUsage(effectiveLive ?? turnUsage, turn);
      } else if (turnUsage !== effectiveLive) {
        addUsage(turnUsage, turn);
      }
    }
  } else if (!hasCompletedTurns && liveUsage != null) {
    addUsage(liveUsage);
  }

  const turnCount = toNonNegativeFinite(baseTelemetry?.turnCount) + activeTurnIds.size;
  const stepCount = toNonNegativeFinite(baseTelemetry?.stepCount) + activeStepCount;
  const selfInputTokens = toNonNegativeFinite(baseTelemetry?.totalInputTokens) + deltaInput;
  const selfCachedInputTokens =
    toNonNegativeFinite(baseTelemetry?.totalCachedInputTokens) + deltaCachedInput;
  const selfOutputTokens = toNonNegativeFinite(baseTelemetry?.totalOutputTokens) + deltaOutput;
  const selfTokens = selfInputTokens + selfOutputTokens;

  const isSubagent = input.isSubagentThread === true;
  const subagentInputTokens = isSubagent
    ? 0
    : toNonNegativeFinite(baseTelemetry?.subagentInputTokens);
  const subagentCachedInputTokens = isSubagent
    ? 0
    : toNonNegativeFinite(baseTelemetry?.subagentCachedInputTokens);
  const subagentOutputTokens = isSubagent
    ? 0
    : toNonNegativeFinite(baseTelemetry?.subagentOutputTokens);
  const subagentTokens = subagentInputTokens + subagentOutputTokens;
  const subagentCount = isSubagent ? 0 : toNonNegativeFinite(baseTelemetry?.subagentCount);

  const totalInputTokens = selfInputTokens + subagentInputTokens;
  const totalCachedInputTokens = selfCachedInputTokens + subagentCachedInputTokens;
  const totalOutputTokens = selfOutputTokens + subagentOutputTokens;
  const totalTokens = totalInputTokens + totalOutputTokens;

  const baseDurationMs = toNonNegativeFinite(baseTelemetry?.totalOutputDurationMs);
  const baseSelfOutput = toNonNegativeFinite(baseTelemetry?.totalOutputTokens);
  const baseTimedOutput =
    baseTelemetry?.timedOutputTokens !== undefined
      ? toNonNegativeFinite(baseTelemetry.timedOutputTokens)
      : baseDurationMs > 0
        ? baseSelfOutput
        : 0;

  let completedFallbackDurationMs = 0;
  let completedFallbackTimedOutput = 0;
  if (baseTelemetry?.timedOutputTokens === undefined) {
    const legacyTimedFallbackIncludesAllCompleted = baseDurationMs > 0;
    for (const turn of completedTurns) {
      const usage = selectTurnUsageSource(turn);
      if (toNonNegativeFinite(usage?.outputDurationMs) > 0) continue;
      const turnOutput = toNonNegativeFinite(usage?.outputTokens);
      if (turnOutput <= 0) continue;
      const fallbackMs = fallbackTurnDurationMs(turn, toolWaitingTurnIds);
      if (fallbackMs <= 0) continue;
      completedFallbackDurationMs += fallbackMs;
      if (!legacyTimedFallbackIncludesAllCompleted) {
        completedFallbackTimedOutput += turnOutput;
      }
    }
  }

  const timedOutputTokens = baseTimedOutput + deltaTimedOutput + completedFallbackTimedOutput;
  const totalOutputDurationMs = baseDurationMs + deltaDurationMs + completedFallbackDurationMs;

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
    selfOutputTokens,
    selfTokens,
    subagentInputTokens,
    subagentCachedInputTokens,
    subagentOutputTokens,
    subagentTokens,
    subagentCount,
    totalInputTokens,
    totalCachedInputTokens,
    totalOutputTokens,
    totalTokens,
    totalTokensLabel,
    cacheHitRateLabel,
    totalOutputDurationMs,
    outputDurationSecondsLabel,
    contextUsage,
    contextUsedOnlyTokens,
    contextUsedOnlyLabel,
    postCompactionPending,
  };
}

export type ComposerTelemetryModel = ReturnType<typeof deriveComposerTelemetry>;
