import {
  canUseMainAgentSnapshot,
  providerTurnTelemetryUsage,
} from "@coop-code/client-runtime/state/orchestration-v2-projection";

import { telemetryTtftMs } from "../composerTelemetry.logic";
import type { DialogTurn, TelemetryJumpTarget, TelemetryTurnTrend } from "./telemetryDialogTypes";
import { duration, epoch, interval, toPercent } from "./telemetryTime";

const CACHE_DROP_MAX_GAP_MS = 5 * 60 * 1000;

function resolveTurnModelKey(turn: DialogTurn): string | null {
  const direct = turn.model?.trim().toLowerCase();
  if (direct) return direct;
  const models = turn.turnTokenUsage?.models
    ?.map((entry) => entry.trim().toLowerCase())
    .filter((entry) => entry.length > 0);
  if (models && models.length > 0) {
    return Array.from(new Set(models)).sort().join(",");
  }
  return null;
}

export interface BuildTrendsOptions {
  readonly compactedTurnIds: ReadonlySet<string>;
  readonly modelSwitchTurnIds?: ReadonlySet<string>;
  readonly standaloneCompactionTimesMs?: readonly number[];
}

export interface BuiltTurnTrend extends Omit<TelemetryTurnTrend, "hasAnomaly" | "anomalyCount"> {
  readonly atMs: number | null;
}

export function buildTrends(
  turns: readonly DialogTurn[],
  options: BuildTrendsOptions,
  now: number,
  targetForTurn: (turn: DialogTurn) => TelemetryJumpTarget,
): BuiltTurnTrend[] {
  const trends: BuiltTurnTrend[] = [];
  const { compactedTurnIds, modelSwitchTurnIds, standaloneCompactionTimesMs = [] } = options;
  let previousHit: number | null = null;
  let previousModel: string | null = null;
  let previousEndMs: number | null = null;
  let skipNextAfterCompaction = false;

  const hadStandaloneCompactionBetween = (prevEnd: number | null, currStart: number | null) => {
    if (prevEnd === null || currStart === null || standaloneCompactionTimesMs.length === 0) {
      return false;
    }
    return standaloneCompactionTimesMs.some((at) => at >= prevEnd && at <= currStart);
  };

  for (const turn of turns) {
    const isCompacted = compactedTurnIds.has(turn.id);
    const usage = turn.turnTokenUsage;
    if (usage?.localCommand) {
      if (isCompacted) skipNextAfterCompaction = true;
      continue;
    }
    const snapshot = canUseMainAgentSnapshot(usage) ? turn.tokenUsage : undefined;
    const inputUsage = usage?.inputTokens !== undefined ? usage : snapshot;
    const inputTokens = inputUsage?.inputTokens ?? null;
    const outputTokens = usage?.outputTokens ?? snapshot?.outputTokens ?? null;
    const usedTokens = turn.tokenUsage?.usedTokens ?? inputTokens;
    const startMs = epoch(turn.startedAt);
    const endMs = epoch(turn.completedAt) ?? startMs;
    const modelKey = resolveTurnModelKey(turn);

    if (usedTokens === null && outputTokens === null) {
      if (isCompacted) skipNextAfterCompaction = true;
      if (modelKey !== null) previousModel = modelKey;
      if (endMs !== null && turn.status !== "pending") previousEndMs = endMs;
      continue;
    }

    const cached = inputUsage?.cachedInputTokens;
    const cachedInputTokens =
      inputTokens == null || cached == null ? null : Math.min(inputTokens, cached);
    const rawCacheCreation = inputUsage?.cacheCreationTokens;
    const cacheCreationTokens =
      inputTokens == null || rawCacheCreation == null
        ? null
        : Math.min(Math.max(0, inputTokens - (cachedInputTokens ?? 0)), rawCacheCreation);
    const cacheHitPercent =
      inputTokens && cached !== undefined ? toPercent(cached, inputTokens) : null;
    const cacheDropPoints =
      previousHit !== null && cacheHitPercent !== null
        ? Math.max(0, Number((previousHit - cacheHitPercent).toFixed(10)))
        : null;
    const valid = inputTokens !== null && inputTokens >= 4000 && cacheHitPercent !== null;

    const currStartMs = startMs ?? endMs;
    const exceededTtlGap =
      previousEndMs !== null &&
      currStartMs !== null &&
      currStartMs - previousEndMs > CACHE_DROP_MAX_GAP_MS;
    const switchedModel =
      Boolean(modelSwitchTurnIds?.has(turn.id)) ||
      (previousModel !== null && modelKey !== null && modelKey !== previousModel);
    const excludedByCompaction =
      isCompacted ||
      skipNextAfterCompaction ||
      hadStandaloneCompactionBetween(previousEndMs, currStartMs);
    const suppressed = excludedByCompaction || switchedModel || exceededTtlGap;

    if (valid) previousHit = cacheHitPercent;
    if (modelKey !== null) previousModel = modelKey;
    if (endMs !== null) previousEndMs = endMs;
    skipNextAfterCompaction = isCompacted;

    const ttftMs = telemetryTtftMs(usage?.ttftMs ?? snapshot?.ttftMs);
    const outputDurationMs = providerTurnTelemetryUsage(turn).outputDurationMs || null;
    const rawCostUsd = usage?.totalCostUsd ?? turn.tokenUsage?.totalCostUsd;
    const costUsd =
      typeof rawCostUsd === "number" && Number.isFinite(rawCostUsd) && rawCostUsd >= 0
        ? rawCostUsd
        : null;

    trends.push({
      cachedInputTokens,
      cacheCreationTokens,
      uncachedInputTokens:
        inputTokens === null || cachedInputTokens === null
          ? null
          : Math.max(0, inputTokens - cachedInputTokens - (cacheCreationTokens ?? 0)),
      totalTurnTokens: (inputTokens ?? 0) + (outputTokens ?? 0),
      cacheDropPoints,
      jumpTarget: targetForTurn(turn),
      turnId: turn.id,
      turnOrdinal: turn.ordinal,
      usedTokens,
      maxTokens: snapshot?.maxTokens ?? null,
      inputTokens,
      outputTokens,
      cacheHitPercent,
      durationMs: duration(interval(turn, now)),
      ttftMs,
      outputDurationMs,
      costUsd,
      compacted: isCompacted,
      warning: valid && !suppressed && cacheDropPoints !== null && cacheDropPoints > 20,
      atMs: endMs,
    });
  }
  return trends;
}
