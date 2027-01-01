import * as DateTime from "effect/DateTime";
import type {
  OrchestrationV2ProviderTurn,
  OrchestrationV2Run,
  OrchestrationV2ThreadProjection,
  OrchestrationV2ThreadTelemetry,
  OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import { telemetryOutputRate, updateOutputTiming } from "../telemetryOutputRate.ts";

type MutableProjection = OrchestrationV2ThreadProjection & {
  telemetry?: OrchestrationV2ThreadTelemetry | undefined;
};

export function findLastEntityIndex<T extends { readonly id: unknown }>(
  items: ReadonlyArray<T>,
  id: unknown,
): number {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    if (items[i]!.id === id) return i;
  }
  return -1;
}

export function findRunFromTail(
  runs: OrchestrationV2ThreadProjection["runs"],
  runId: OrchestrationV2Run["id"],
): OrchestrationV2Run | undefined {
  for (let i = runs.length - 1; i >= 0; i -= 1) {
    const candidate = runs[i]!;
    if (candidate.id === runId) return candidate;
  }
  return undefined;
}

export const EMPTY_THREAD_TELEMETRY: OrchestrationV2ThreadTelemetry = {
  turnCount: 0,
  stepCount: 0,
  totalInputTokens: 0,
  totalCachedInputTokens: 0,
  totalOutputTokens: 0,
  totalOutputDurationMs: 0,
  timedOutputTokens: 0,
  compactionCount: 0,
  subagentInputTokens: 0,
  subagentCachedInputTokens: 0,
  subagentOutputTokens: 0,
  subagentCount: 0,
};

function isActiveTelemetryStatus(status: string): boolean {
  return (
    status === "idle" ||
    status === "pending" ||
    status === "starting" ||
    status === "running" ||
    status === "waiting"
  );
}

function toNonNegativeInt(value: number | null | undefined): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.floor(value) : 0;
}

// When the provider cannot attribute costs, the snapshot can cover compaction
// or an entire agent tree. It cannot fill gaps in the main agent's counters.
export function canUseMainAgentSnapshot(usage: OrchestrationV2ProviderTurn["turnTokenUsage"]) {
  return (
    !usage?.localCommand &&
    (usage?.usageStatus !== "unavailable" ||
      (usage.compactionUsage == null && usage.otherUsage == null && !usage.hasSubagents))
  );
}

export function providerTurnTelemetryUsage(
  turn: Pick<OrchestrationV2ProviderTurn, "turnTokenUsage" | "tokenUsage">,
) {
  // A partial per-turn report may have only output, or only input.
  const usage = turn.turnTokenUsage?.localCommand ? undefined : turn.turnTokenUsage;
  const fallback = canUseMainAgentSnapshot(turn.turnTokenUsage) ? turn.tokenUsage : undefined;
  const rawOutput = usage?.outputTokens ?? fallback?.outputTokens ?? 0;
  const rawDurationMs = usage?.outputDurationMs ?? fallback?.outputDurationMs ?? 0;
  const timed = telemetryOutputRate(rawOutput, rawDurationMs) !== null;
  return {
    inputTokens: toNonNegativeInt(usage?.inputTokens ?? fallback?.inputTokens),
    cachedInputTokens: toNonNegativeInt(usage?.cachedInputTokens ?? fallback?.cachedInputTokens),
    cacheCreationTokens: toNonNegativeInt(
      usage?.cacheCreationTokens ?? fallback?.cacheCreationTokens,
    ),
    ttftMs: timingMs(usage?.ttftMs ?? fallback?.ttftMs, 0),
    outputTokens: toNonNegativeInt(rawOutput),
    outputDurationMs: timed ? rawDurationMs : 0,
    timedOutputTokens: timed ? rawOutput : 0,
  };
}

export function timingMs(value: unknown, minimum: number) {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= minimum
    ? value
    : undefined;
}

export type ProjectedTurn = OrchestrationV2ThreadProjection["providerTurns"][number];

function providerTurnRunId(
  projection: Pick<OrchestrationV2ThreadProjection, "attempts" | "nodes">,
  turn: Pick<ProjectedTurn, "runAttemptId" | "nodeId">,
): OrchestrationV2Run["id"] | undefined {
  if (turn.runAttemptId !== null) {
    const attemptIndex = findLastEntityIndex(projection.attempts, turn.runAttemptId);
    if (attemptIndex !== -1) return projection.attempts[attemptIndex]!.runId;
  }
  const nodeIndex = findLastEntityIndex(projection.nodes, turn.nodeId);
  if (nodeIndex !== -1) return projection.nodes[nodeIndex]!.runId ?? undefined;
  return undefined;
}

function isRunRolledBack(
  runs: OrchestrationV2ThreadProjection["runs"],
  runId: OrchestrationV2Run["id"] | null | undefined,
): boolean {
  return runId != null && findRunFromTail(runs, runId)?.status === "rolled_back";
}

function isSettledModelTurn(turn: ProjectedTurn) {
  return (
    !turn.turnTokenUsage?.localCommand &&
    !isActiveTelemetryStatus(turn.status) &&
    turn.status !== "rolled_back"
  );
}

function isCountedTelemetryTurn(
  draft: Pick<OrchestrationV2ThreadProjection, "runs" | "attempts" | "nodes">,
  turn: ProjectedTurn | undefined,
): turn is ProjectedTurn {
  if (turn === undefined || !isSettledModelTurn(turn)) {
    return false;
  }
  return !isRunRolledBack(draft.runs, providerTurnRunId(draft, turn));
}

function shouldCountTurnOtherUsage(
  draft: Pick<OrchestrationV2ThreadProjection, "thread" | "subagents">,
  turn: Pick<ProjectedTurn, "nodeId">,
): boolean {
  return (
    draft.thread.lineage?.relationshipToParent !== "subagent" &&
    !draft.subagents.some(
      (agent) =>
        agent.parentNodeId === turn.nodeId &&
        agent.origin === "app_owned" &&
        agent.childThreadId !== null,
    )
  );
}

function countTurnSteps(
  draft: Pick<OrchestrationV2ThreadProjection, "runs" | "turnItems">,
  turnId: ProjectedTurn["id"],
): number {
  let steps = 0;
  for (const item of draft.turnItems) {
    if (
      item.type !== "user_message" &&
      item.status !== "rolled_back" &&
      item.providerTurnId === turnId &&
      !isRunRolledBack(draft.runs, item.runId)
    ) {
      steps += 1;
    }
  }
  return steps;
}

export function isCountedStepItem(
  draft: Pick<OrchestrationV2ThreadProjection, "runs" | "attempts" | "nodes" | "providerTurns">,
  item: OrchestrationV2TurnItem | undefined,
): boolean {
  if (item === undefined || item.type === "user_message" || item.status === "rolled_back") {
    return false;
  }
  if (item.providerTurnId !== null) {
    const turnIndex = findLastEntityIndex(draft.providerTurns, item.providerTurnId);
    if (turnIndex === -1 || !isCountedTelemetryTurn(draft, draft.providerTurns[turnIndex])) {
      return false;
    }
    return !isRunRolledBack(draft.runs, item.runId);
  }
  if (isActiveTelemetryStatus(item.status)) return false;
  return !isRunRolledBack(draft.runs, item.runId);
}

function settledCost(
  draft: MutableProjection,
  before: OrchestrationV2ThreadTelemetry,
  delta: { cost: number; savings: number; unpricedTurns: number; hasPrice: boolean },
): void {
  const current = draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
  const { estimatedCostUsd, cacheSavingsUsd, partialCost, ...rest } = current;
  const previous =
    estimatedCostUsd !== undefined && cacheSavingsUsd !== undefined
      ? { estimatedCostUsd, cacheSavingsUsd }
      : partialCost;
  const children = Boolean(current.subagentInputTokens || current.subagentOutputTokens);
  const hadChildren = Boolean(before.subagentInputTokens || before.subagentOutputTokens);
  if (current.turnCount === 0 && !children) {
    draft.telemetry = rest;
    return;
  }
  let cost = (previous?.estimatedCostUsd ?? 0) + delta.cost;
  let savings = (previous?.cacheSavingsUsd ?? 0) + delta.savings;
  let complete =
    !children &&
    delta.unpricedTurns <= 0 &&
    ((before.turnCount === 0 && !hadChildren) ||
      (estimatedCostUsd !== undefined && cacheSavingsUsd !== undefined));
  let known = previous !== undefined || delta.hasPrice;

  // Keep the server subtotal across a paged history. Only rescan when an old
  // snapshot lacks prices, or a correction/rollback can restore full coverage.
  const recover = delta.unpricedTurns < 0 || (hadChildren && !children);
  if (
    (!previous && before.turnCount > 0 && delta.hasPrice) ||
    (!complete && (recover || delta.cost < 0) && draft.providerTurns.length >= current.turnCount)
  ) {
    let priced = 0;
    let loaded = 0;
    let loadedCost = 0;
    let loadedSavings = 0;
    for (const turn of draft.providerTurns) {
      if (!isCountedTelemetryTurn(draft, turn)) continue;
      loaded++;
      if (!turn.usageEstimate) continue;
      priced++;
      loadedCost += turn.usageEstimate.estimatedCostUsd;
      loadedSavings += turn.usageEstimate.cacheSavingsUsd;
    }
    const fullHistory = loaded === current.turnCount;
    if (!previous || (fullHistory && !children)) {
      known = priced > 0;
      cost = loadedCost;
      savings = loadedSavings;
      complete = fullHistory && !children && priced === loaded;
    }
  }
  if (!known || !Number.isFinite(cost) || !Number.isFinite(savings)) {
    draft.telemetry = rest;
    return;
  }
  const estimate = { estimatedCostUsd: Math.max(0, cost), cacheSavingsUsd: savings };
  draft.telemetry = complete ? { ...rest, ...estimate } : { ...rest, partialCost: estimate };
}

type Breakdown = NonNullable<OrchestrationV2ThreadTelemetry["compactionUsage"]>;

function tokenDelta() {
  return { inputTokens: 0, cachedInputTokens: 0, cacheCreationTokens: 0, outputTokens: 0 };
}

function addTokens(delta: ReturnType<typeof tokenDelta>, usage: Breakdown, sign: number) {
  delta.inputTokens += sign * toNonNegativeInt(usage.inputTokens);
  delta.cachedInputTokens += sign * toNonNegativeInt(usage.cachedInputTokens);
  delta.cacheCreationTokens += sign * toNonNegativeInt(usage.cacheCreationTokens);
  delta.outputTokens += sign * toNonNegativeInt(usage.outputTokens);
}

function telemetryDelta() {
  return {
    turns: 0,
    steps: 0,
    main: tokenDelta(),
    child: tokenDelta(),
    compact: tokenDelta(),
    timed: 0,
    duration: 0,
    ttftSumMs: 0,
    ttftCount: 0,
    cost: 0,
    savings: 0,
    unpricedTurns: 0,
    hasPrice: false,
  };
}

type Delta = ReturnType<typeof telemetryDelta>;

// Replacements subtract the old reading and add the new one before clamping.
// A run rollback uses the same contributions with the opposite sign.
function addTurn(draft: MutableProjection, delta: Delta, turn: ProjectedTurn, sign: number) {
  const usage = turn.turnTokenUsage;
  const main = providerTurnTelemetryUsage(turn);
  delta.turns += sign;
  addTokens(delta.main, main, sign);
  delta.timed += sign * main.timedOutputTokens;
  delta.duration += sign * main.outputDurationMs;
  if (main.ttftMs !== undefined) {
    delta.ttftSumMs += sign * main.ttftMs;
    delta.ttftCount += sign;
  }
  const compact =
    usage?.compactionUsage ?? (usage?.hasSubagents === false ? usage.otherUsage : undefined);
  if (compact) addTokens(delta.compact, compact, sign);
  if (usage?.hasSubagents === true && usage.otherUsage && shouldCountTurnOtherUsage(draft, turn)) {
    addTokens(delta.child, usage.otherUsage, sign);
  }
  if (turn.usageEstimate) {
    delta.hasPrice = true;
    delta.cost += sign * turn.usageEstimate.estimatedCostUsd;
    delta.savings += sign * turn.usageEstimate.cacheSavingsUsd;
  } else {
    delta.unpricedTurns += sign;
  }
}

function applyDelta(draft: MutableProjection, delta: Delta) {
  const base = draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
  const add = (previous: number | undefined, change: number) =>
    Math.max(0, (previous ?? 0) + change);
  const { compactionUsage: old, ...rest } = base;
  const inputTokens = add(old?.inputTokens, delta.compact.inputTokens);
  const outputTokens = add(old?.outputTokens, delta.compact.outputTokens);
  const cachedInputTokens = add(old?.cachedInputTokens, delta.compact.cachedInputTokens);
  const cacheCreationTokens = add(old?.cacheCreationTokens, delta.compact.cacheCreationTokens);
  const compact =
    inputTokens || outputTokens || cachedInputTokens || cacheCreationTokens
      ? {
          inputTokens,
          outputTokens,
          ...(cachedInputTokens ? { cachedInputTokens } : {}),
          ...(cacheCreationTokens ? { cacheCreationTokens } : {}),
        }
      : undefined;
  draft.telemetry = {
    ...rest,
    turnCount: add(base.turnCount, delta.turns),
    stepCount: add(base.stepCount, delta.steps),
    totalInputTokens: add(base.totalInputTokens, delta.main.inputTokens),
    totalCachedInputTokens: add(base.totalCachedInputTokens, delta.main.cachedInputTokens),
    totalCacheCreationTokens: add(base.totalCacheCreationTokens, delta.main.cacheCreationTokens),
    totalOutputTokens: add(base.totalOutputTokens, delta.main.outputTokens),
    ...updateOutputTiming(base, delta.timed, delta.duration),
    ttftSumMs: add(base.ttftSumMs, delta.ttftSumMs),
    ttftCount: add(base.ttftCount, delta.ttftCount),
    subagentInputTokens: add(base.subagentInputTokens, delta.child.inputTokens),
    subagentCachedInputTokens: add(base.subagentCachedInputTokens, delta.child.cachedInputTokens),
    subagentCacheCreationTokens: add(
      base.subagentCacheCreationTokens,
      delta.child.cacheCreationTokens,
    ),
    subagentOutputTokens: add(base.subagentOutputTokens, delta.child.outputTokens),
    ...(compact ? { compactionUsage: compact } : {}),
  };
  if (delta.turns || delta.unpricedTurns || delta.hasPrice) settledCost(draft, base, delta);
}

export function updateTurnTelemetry(
  draft: MutableProjection,
  previous: ProjectedTurn | undefined,
  next: ProjectedTurn,
) {
  if ((previous?.status === "rolled_back") !== (next.status === "rolled_back")) {
    updateCompactionOwner(draft, { turnId: next.id }, next.status === "rolled_back");
  }
  const countedBefore = isCountedTelemetryTurn(draft, previous);
  const countedNow = isCountedTelemetryTurn(draft, next);
  if (!countedBefore && !countedNow) return;
  const delta = telemetryDelta();
  if (countedBefore) addTurn(draft, delta, previous, -1);
  if (countedNow) addTurn(draft, delta, next, 1);
  if (delta.turns) delta.steps = delta.turns * countTurnSteps(draft, next.id);
  applyDelta(draft, delta);
}

export function updateRunRollbackTelemetry(
  draft: MutableProjection,
  runId: OrchestrationV2Run["id"],
  rollback: boolean,
): void {
  updateCompactionOwner(draft, { runId }, rollback);
  const sign = rollback ? -1 : 1;
  const affectedTurnIds = new Set<ProjectedTurn["id"]>();
  const delta = telemetryDelta();
  for (const turn of draft.providerTurns) {
    if (!isSettledModelTurn(turn) || providerTurnRunId(draft, turn) !== runId) continue;
    affectedTurnIds.add(turn.id);
    addTurn(draft, delta, turn, sign);
  }
  for (const item of draft.turnItems) {
    if (item.type === "user_message" || item.status === "rolled_back") continue;
    if (item.providerTurnId !== null && affectedTurnIds.has(item.providerTurnId)) {
      if (item.runId === runId || !isRunRolledBack(draft.runs, item.runId)) delta.steps += sign;
    } else if (item.runId === runId) {
      if (item.providerTurnId === null) {
        if (!isActiveTelemetryStatus(item.status)) delta.steps += sign;
      } else {
        const index = findLastEntityIndex(draft.providerTurns, item.providerTurnId);
        if (isCountedTelemetryTurn(draft, draft.providerTurns[index])) delta.steps += sign;
      }
    }
  }
  if (!delta.turns && !delta.steps) return;
  if (rollback && !draft.telemetry) return;
  applyDelta(draft, delta);
}

type CompactionItem = Extract<OrchestrationV2TurnItem, { type: "compaction" }>;
type Owner = { runId: OrchestrationV2Run["id"] } | { turnId: ProjectedTurn["id"] };
type CompactionOwner = Pick<CompactionItem, "runId"> & {
  providerTurnId?: ProjectedTurn["id"] | null | undefined;
};

// A compaction can have a run, a provider turn, or both. During rollback,
// discount only the changing owner so a second rollback cannot subtract it twice.
function eligibleCompaction(draft: MutableProjection, item: CompactionOwner, changing?: Owner) {
  const turn =
    item.providerTurnId == null
      ? undefined
      : draft.providerTurns[findLastEntityIndex(draft.providerTurns, item.providerTurnId)];
  const runId = turn && providerTurnRunId(draft, turn);
  const changingTurn = changing && "turnId" in changing && changing.turnId === item.providerTurnId;
  const changingRun = changing && "runId" in changing ? changing.runId : undefined;
  if (
    changing &&
    !changingTurn &&
    (changingRun === undefined || (changingRun !== item.runId && changingRun !== runId))
  )
    return false;
  return (
    (changingTurn || turn?.status !== "rolled_back") &&
    (changingRun === item.runId || !isRunRolledBack(draft.runs, item.runId)) &&
    (changingRun === runId || !isRunRolledBack(draft.runs, runId))
  );
}

export function completedCompaction(
  draft: MutableProjection,
  item: OrchestrationV2TurnItem | undefined,
): item is CompactionItem {
  return (
    item?.type === "compaction" && item.status === "completed" && eligibleCompaction(draft, item)
  );
}

function updateCompactionOwner(draft: MutableProjection, owner: Owner, rollback: boolean) {
  let count = 0;
  const latest = draft.telemetry?.latestCompaction;
  const affectedLatest = latest && eligibleCompaction(draft, latest, owner);
  let loadedLatest = false;
  for (const item of draft.turnItems) {
    if (item.type !== "compaction" || item.status !== "completed") continue;
    if (item.id === latest?.itemId) loadedLatest = true;
    if (eligibleCompaction(draft, item, owner)) count++;
  }
  if (rollback && affectedLatest && !loadedLatest) count++;
  if (count)
    updateCompactions(draft, rollback ? -count : count, !rollback || Boolean(affectedLatest));
}

export function updateCompactions(draft: MutableProjection, delta: number, refreshLatest: boolean) {
  const base = draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
  let latestCompaction = base.latestCompaction;
  if (refreshLatest) {
    let latest: CompactionItem | undefined;
    let loadedLatest = false;
    for (const item of draft.turnItems) {
      if (item.id === base.latestCompaction?.itemId) loadedLatest = true;
      if (!completedCompaction(draft, item)) continue;
      const time = DateTime.toEpochMillis(item.completedAt ?? item.updatedAt);
      const latestTime = latest
        ? DateTime.toEpochMillis(latest.completedAt ?? latest.updatedAt)
        : -1;
      if (
        !latest ||
        time > latestTime ||
        (time === latestTime &&
          (item.ordinal > latest.ordinal ||
            (item.ordinal === latest.ordinal && item.id > latest.id)))
      ) {
        latest = item;
      }
    }
    // A backfill may be older than the latest record outside this page.
    const keepUnloaded =
      !loadedLatest &&
      latestCompaction?.completedAt != null &&
      eligibleCompaction(draft, latestCompaction) &&
      latest &&
      DateTime.toEpochMillis(latestCompaction.completedAt) >
        DateTime.toEpochMillis(latest.completedAt ?? latest.updatedAt);
    if (!keepUnloaded)
      latestCompaction = latest && {
        itemId: latest.id,
        runId: latest.runId,
        providerTurnId: latest.providerTurnId,
        trigger: latest.trigger,
        beforeTokenCount: latest.beforeTokenCount,
        afterTokenCount: latest.afterTokenCount,
        completedAt: latest.completedAt,
      };
  }
  draft.telemetry = {
    ...base,
    compactionCount: Math.max(0, (base.compactionCount ?? 0) + delta),
    latestCompaction,
  };
}
