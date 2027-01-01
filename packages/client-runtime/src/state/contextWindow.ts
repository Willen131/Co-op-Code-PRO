import {
  resolveIdleCompaction,
  type ModelSelection,
  type OrchestrationV2ProviderTurn,
  type OrchestrationV2ProviderTurnTokenUsage,
  type OrchestrationV2ProviderThread,
  type RunId,
  type ServerProvider,
  type ServerSettings,
  type ThreadTokenUsageSnapshot,
} from "@coop-code/contracts";
import {
  CLAUDE_RESUME_COMPACTION_NEVER_ANSWER,
  COMPACTION_SUGGESTION_MIN_TOKENS,
  isClaudeResumeCompactionQuestion,
} from "@coop-code/shared/claudeCompaction";
import * as DateTime from "effect/DateTime";

import { resolvePendingHandoff } from "../handoff.ts";
import type { ThreadStructure, ThreadStructureTurnItem } from "./models.ts";

// Fallback TTL: Claude's 1h cache plus slack.
const CLAUDE_RESUME_COMPACTION_FALLBACK_MS = 70 * 60_000;

// A typed `/compact`, with or without instructions, is already the compaction. Queueing a
// bare one ahead of it would run an uninstructed compaction first and charge for two.
export const COMPACT_COMMAND_PATTERN = /^\/compact(?:\s|$)/i;

function asFiniteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

type NullableContextWindowUsage = {
  readonly [Key in keyof ThreadTokenUsageSnapshot]: undefined extends ThreadTokenUsageSnapshot[Key]
    ? Exclude<ThreadTokenUsageSnapshot[Key], undefined> | null
    : ThreadTokenUsageSnapshot[Key];
};

export type ContextWindowSnapshot = NullableContextWindowUsage & {
  readonly remainingTokens: number | null;
  readonly usedPercentage: number | null;
  readonly remainingPercentage: number | null;
  readonly updatedAt: string;
};

type ProviderWindow = Pick<
  OrchestrationV2ProviderThread,
  "id" | "contextUsage" | "postCompactionPending"
>;

function waitingForUsage(thread?: ProviderWindow | null) {
  return thread?.postCompactionPending === true && thread.contextUsage == null;
}

type MeteredTurn = Pick<OrchestrationV2ProviderTurn, "providerThreadId" | "tokenUsage"> &
  Partial<Pick<OrchestrationV2ProviderTurn, "status" | "runAttemptId" | "nodeId">>;
type WindowProjection = Pick<ThreadStructure, "thread" | "contextTransfers"> &
  Partial<Pick<ThreadStructure, "runs" | "attempts" | "nodes">>;

// Older logs may revoke only the owning run. Match its attempt first, since
// retries can share a node. Skip building the two maps on ordinary threads.
function revokedTurnOwners(projection: WindowProjection | null | undefined) {
  if (!projection?.runs?.some((run) => run.status === "rolled_back")) return null;
  const revoked = new Set(
    projection.runs.filter((run) => run.status === "rolled_back").map((run) => run.id),
  );
  const attempts = new Map(projection.attempts?.map((attempt) => [attempt.id, attempt.runId]));
  const nodes = new Map(projection.nodes?.map((node) => [node.id, node.runId]));
  return (turn: MeteredTurn) => {
    const attempt = turn.runAttemptId == null ? null : attempts.get(turn.runAttemptId);
    const owner = attempt ?? (turn.nodeId == null ? null : nodes.get(turn.nodeId));
    return owner != null && revoked.has(owner);
  };
}

/**
 * Newest report by timestamp among the active provider thread's turns, since a provider switch leaves
 * the previous provider's report behind. Without an active provider thread, every turn is a candidate.
 */
export function latestProviderTurnTokenUsage(
  turns: ReadonlyArray<MeteredTurn>,
  projection?: WindowProjection | null,
  providerThread?: ProviderWindow | null,
): OrchestrationV2ProviderTurnTokenUsage | null {
  // The compaction item may have paged out. Earlier turns still count for billing,
  // but cannot describe the size of the new context.
  if (waitingForUsage(providerThread)) return null;
  let latest: OrchestrationV2ProviderTurnTokenUsage | null = null;
  const revoked = revokedTurnOwners(projection);
  for (const turn of turns) {
    const { providerThreadId, tokenUsage } = turn;
    if (tokenUsage === undefined || turn.status === "rolled_back" || revoked?.(turn)) continue;
    if (providerThread != null && providerThreadId !== providerThread.id) continue;
    // Ties go to the later entry, since live upserts append.
    if (latest === null || Date.parse(tokenUsage.updatedAt) >= Date.parse(latest.updatedAt)) {
      latest = tokenUsage;
    }
  }
  if (latest !== null || projection == null || providerThread?.contextUsage != null) return latest;
  const forkedFrom = projection.thread.forkedFrom;
  if (forkedFrom?.type !== "run") return null;
  return (
    projection.contextTransfers.find(
      (transfer) =>
        transfer.type === "fork" &&
        transfer.targetThreadId === projection.thread.id &&
        transfer.sourceThreadId === forkedFrom.threadId &&
        transfer.sourcePoint.runId === forkedFrom.runId &&
        transfer.sourceProviderInstanceId === projection.thread.modelSelection.instanceId &&
        (transfer.status === "pending" || transfer.resolution?.strategy === "native_fork"),
    )?.sourceTokenUsage ?? null
  );
}

type CompactionItem = Extract<ThreadStructureTurnItem, { readonly type: "compaction" }>;

// A retired provider thread's items say nothing about the active conversation.
function isRetiredProviderThreadItem(
  item: CompactionItem,
  providerThread: Pick<OrchestrationV2ProviderThread, "id"> | null | undefined,
): boolean {
  return (
    providerThread != null &&
    item.providerThreadId != null &&
    item.providerThreadId !== providerThread.id
  );
}

function compactionSnapshot(
  item: CompactionItem,
  updatedAt: string,
  limits: Required<
    Pick<
      ContextWindowSnapshot,
      "maxTokens" | "compactsAutomatically" | "autoCompactThreshold" | "autoCompactThresholdSource"
    >
  >,
): ContextWindowSnapshot | null {
  const { maxTokens } = limits;
  const usedTokens = asFiniteNumber(item.afterTokenCount);
  if (usedTokens === null || usedTokens < 0) return null;
  const usedPercentage =
    maxTokens !== null && maxTokens > 0 ? Math.min(100, (usedTokens / maxTokens) * 100) : null;
  return {
    usedTokens,
    totalProcessedTokens: asFiniteNumber(item.beforeTokenCount),
    ...limits,
    remainingTokens: maxTokens !== null ? Math.max(0, Math.round(maxTokens - usedTokens)) : null,
    usedPercentage,
    remainingPercentage: usedPercentage !== null ? Math.max(0, 100 - usedPercentage) : null,
    inputTokens: null,
    cachedInputTokens: null,
    outputTokens: null,
    reasoningOutputTokens: null,
    lastUsedTokens: null,
    lastInputTokens: null,
    lastCachedInputTokens: null,
    lastOutputTokens: null,
    lastReasoningOutputTokens: null,
    toolUses: null,
    durationMs: null,
    cost: null,
    updatedAt,
  };
}

export function deriveLatestContextWindowSnapshot(
  entries: ReadonlyArray<{
    readonly item: ThreadStructureTurnItem;
  }>,
  liveUsage?: OrchestrationV2ProviderTurnTokenUsage | null,
  providerThread?: (ProviderWindow & Pick<OrchestrationV2ProviderThread, "updatedAt">) | null,
): ContextWindowSnapshot | null {
  if (waitingForUsage(providerThread)) return null;
  const providerUsage = providerThread?.contextUsage;
  const maxTokens =
    positiveTokenLimit(liveUsage?.maxTokens) ?? positiveTokenLimit(providerUsage?.maxTokens);
  const compactsAutomatically =
    liveUsage?.compactsAutomatically ?? providerUsage?.compactsAutomatically ?? true;
  const thresholdUsage = liveUsage?.autoCompactThreshold != null ? liveUsage : providerUsage;
  const autoCompactThreshold = compactsAutomatically
    ? positiveTokenLimit(thresholdUsage?.autoCompactThreshold)
    : null;
  const limits = {
    maxTokens,
    compactsAutomatically,
    autoCompactThreshold,
    autoCompactThresholdSource:
      autoCompactThreshold === null ? null : (thresholdUsage?.autoCompactThresholdSource ?? null),
  };
  const latestCompletedCompaction = entries.findLast(
    (entry): entry is { readonly item: CompactionItem } =>
      entry.item.type === "compaction" &&
      entry.item.status === "completed" &&
      !isRetiredProviderThreadItem(entry.item, providerThread),
  )?.item;
  const usageUpdatedAt =
    liveUsage?.updatedAt ??
    (providerThread?.contextUsage != null ? DateTime.formatIso(providerThread.updatedAt) : null);
  if (latestCompletedCompaction !== undefined) {
    const compactedAt = DateTime.formatIso(
      latestCompletedCompaction.completedAt ?? latestCompletedCompaction.updatedAt,
    );
    // Usage reported before the compaction describes the context it just discarded; usage at
    // the same instant is the provider's own post-compaction report.
    if (usageUpdatedAt === null || Date.parse(compactedAt) > Date.parse(usageUpdatedAt)) {
      return compactionSnapshot(latestCompletedCompaction, compactedAt, limits);
    }
  }

  if (liveUsage != null) {
    const usedTokens = Math.max(0, liveUsage.usedTokens);
    const usedPercentage =
      maxTokens !== null && maxTokens > 0 ? Math.min(100, (usedTokens / maxTokens) * 100) : null;
    const remainingTokens =
      maxTokens !== null ? Math.max(0, Math.round(maxTokens - usedTokens)) : null;
    const remainingPercentage = usedPercentage !== null ? Math.max(0, 100 - usedPercentage) : null;
    return {
      usedTokens,
      ...(liveUsage.estimated ? { estimated: true } : {}),
      totalProcessedTokens: null,
      ...limits,
      remainingTokens,
      usedPercentage,
      remainingPercentage,
      inputTokens: liveUsage.inputTokens ?? null,
      cachedInputTokens: liveUsage.cachedInputTokens ?? null,
      outputTokens: liveUsage.outputTokens ?? null,
      reasoningOutputTokens: liveUsage.reasoningOutputTokens ?? null,
      lastUsedTokens: null,
      lastInputTokens: null,
      lastCachedInputTokens: null,
      lastOutputTokens: null,
      lastReasoningOutputTokens: null,
      toolUses: null,
      durationMs: null,
      cost: null,
      updatedAt: liveUsage.updatedAt,
    };
  }
  const providerUsageUpdatedAt = providerThread?.updatedAt;
  if (
    providerUsage !== null &&
    providerUsage !== undefined &&
    providerUsageUpdatedAt !== undefined
  ) {
    const usedTokens = providerUsage.usedTokens;
    const usedPercentage =
      maxTokens !== null && maxTokens > 0 ? Math.min(100, (usedTokens / maxTokens) * 100) : null;
    return {
      usedTokens,
      ...(providerUsage.estimated ? { estimated: true } : {}),
      totalProcessedTokens: asFiniteNumber(providerUsage.totalProcessedTokens),
      ...limits,
      remainingTokens: maxTokens === null ? null : Math.max(0, Math.round(maxTokens - usedTokens)),
      usedPercentage,
      remainingPercentage: usedPercentage === null ? null : Math.max(0, 100 - usedPercentage),
      inputTokens: asFiniteNumber(providerUsage.inputTokens),
      cachedInputTokens: asFiniteNumber(providerUsage.cachedInputTokens),
      outputTokens: asFiniteNumber(providerUsage.outputTokens),
      reasoningOutputTokens: asFiniteNumber(providerUsage.reasoningOutputTokens),
      lastUsedTokens: asFiniteNumber(providerUsage.lastUsedTokens),
      lastInputTokens: asFiniteNumber(providerUsage.lastInputTokens),
      lastCachedInputTokens: asFiniteNumber(providerUsage.lastCachedInputTokens),
      lastOutputTokens: asFiniteNumber(providerUsage.lastOutputTokens),
      lastReasoningOutputTokens: asFiniteNumber(providerUsage.lastReasoningOutputTokens),
      toolUses: asFiniteNumber(providerUsage.toolUses),
      durationMs: asFiniteNumber(providerUsage.durationMs),
      compactsAutomatically: providerUsage.compactsAutomatically ?? null,
      cost: providerUsage.cost ?? null,
      updatedAt: DateTime.formatIso(providerUsageUpdatedAt),
    };
  }
  for (let index = entries.length - 1; index >= 0; index -= 1) {
    const item = entries[index]?.item;
    if (item?.type !== "compaction" || isRetiredProviderThreadItem(item, providerThread)) {
      continue;
    }
    const snapshot = compactionSnapshot(
      item,
      DateTime.formatIso(item.startedAt ?? item.updatedAt),
      limits,
    );
    if (snapshot !== null) return snapshot;
  }

  return null;
}

export interface PostCompactionPendingContext {
  readonly status: "compacted_pending";
  readonly maxTokens: number | null;
  readonly beforeTokenCount: number | null;
  readonly compactedAt: string;
  readonly autoCompactThreshold: number | null;
  readonly autoCompactThresholdSource:
    | ThreadTokenUsageSnapshot["autoCompactThresholdSource"]
    | null;
  readonly compactsAutomatically: boolean | null;
}

export interface DerivePostCompactionPendingContextFallback {
  readonly modelMaxContextTokens?: number | null | undefined;
  readonly autoCompactThreshold?: number | null | undefined;
  readonly autoCompactThresholdSource?:
    | ThreadTokenUsageSnapshot["autoCompactThresholdSource"]
    | null
    | undefined;
  readonly compactsAutomatically?: boolean | null | undefined;
}

function positiveTokenLimit(value: unknown): number | null {
  const limit = asFiniteNumber(value);
  return limit !== null && limit > 0 ? limit : null;
}

export function derivePostCompactionPendingContext(
  entries: ReadonlyArray<{
    readonly item: ThreadStructureTurnItem;
  }>,
  liveUsage?: OrchestrationV2ProviderTurnTokenUsage | null,
  providerThread?: (ProviderWindow & Pick<OrchestrationV2ProviderThread, "updatedAt">) | null,
  fallback?: number | DerivePostCompactionPendingContextFallback | null,
): PostCompactionPendingContext | null {
  if (deriveLatestContextWindowSnapshot(entries, liveUsage, providerThread) !== null) return null;

  const compaction = entries.findLast(
    (entry): entry is { readonly item: CompactionItem } =>
      entry.item.type === "compaction" &&
      entry.item.status === "completed" &&
      !isRetiredProviderThreadItem(entry.item, providerThread),
  )?.item;
  const pending = waitingForUsage(providerThread);
  const compacted =
    compaction?.completedAt ??
    compaction?.updatedAt ??
    (pending ? providerThread?.updatedAt : null);
  if (!compacted) return null;
  const compactedAt = DateTime.formatIso(compacted);
  const usageUpdatedAt =
    liveUsage?.updatedAt ??
    (providerThread?.contextUsage != null ? DateTime.formatIso(providerThread.updatedAt) : null);
  if (!pending && usageUpdatedAt !== null && Date.parse(compactedAt) <= Date.parse(usageUpdatedAt))
    return null;

  const fallbackObj = typeof fallback === "number" ? { modelMaxContextTokens: fallback } : fallback;
  const providerUsage = providerThread?.contextUsage;
  const maxTokens =
    positiveTokenLimit(liveUsage?.maxTokens) ??
    positiveTokenLimit(providerUsage?.maxTokens) ??
    positiveTokenLimit(fallbackObj?.modelMaxContextTokens);
  const compactsAutomatically =
    liveUsage?.compactsAutomatically ??
    providerUsage?.compactsAutomatically ??
    fallbackObj?.compactsAutomatically ??
    (liveUsage != null ? true : null);
  const thresholdUsage =
    compactsAutomatically === false
      ? null
      : [liveUsage, providerUsage, fallbackObj].find(
          (usage) => positiveTokenLimit(usage?.autoCompactThreshold) !== null,
        );
  const beforeTokenCount = asFiniteNumber(compaction?.beforeTokenCount);
  return {
    status: "compacted_pending",
    maxTokens,
    beforeTokenCount: beforeTokenCount !== null && beforeTokenCount >= 0 ? beforeTokenCount : null,
    compactedAt,
    autoCompactThreshold: thresholdUsage?.autoCompactThreshold ?? null,
    autoCompactThresholdSource: thresholdUsage?.autoCompactThresholdSource ?? null,
    compactsAutomatically,
  };
}

export function hasDismissedResumeCompaction(
  activities: ReadonlyArray<{ readonly kind: string; readonly payload: unknown }>,
): boolean {
  return activities.some((activity) => {
    if (activity.kind !== "user-input.resolved") return false;
    const payload = activity.payload;
    if (!payload || typeof payload !== "object") return false;
    const answers = (payload as { readonly answers?: unknown }).answers;
    if (!answers || typeof answers !== "object" || Array.isArray(answers)) return false;

    return Object.entries(answers).some(
      ([question, answer]) =>
        isClaudeResumeCompactionQuestion(question) &&
        answer === CLAUDE_RESUME_COMPACTION_NEVER_ANSWER,
    );
  });
}

export function shouldOfferResumeCompaction(input: {
  readonly provider: string | null | undefined;
  readonly usedTokens: number | null | undefined;
  readonly updatedAt: string | null | undefined;
  readonly promptCacheTtlMs?: number | undefined;
  readonly now: string;
}): boolean {
  if (
    input.provider !== "claudeAgent" ||
    (input.usedTokens ?? 0) < COMPACTION_SUGGESTION_MIN_TOKENS
  ) {
    return false;
  }

  const updatedAt = Date.parse(input.updatedAt ?? "");
  const now = Date.parse(input.now);
  return (
    Number.isFinite(updatedAt) &&
    Number.isFinite(now) &&
    now - updatedAt >= (input.promptCacheTtlMs ?? CLAUDE_RESUME_COMPACTION_FALLBACK_MS)
  );
}

function hasCompactableHistory(
  runs: ThreadStructure["runs"],
  entries: ReadonlyArray<{ readonly item: ThreadStructureTurnItem }>,
) {
  const compactRuns = new Set<RunId>();
  for (const { item } of entries) {
    if (item.type !== "user_message") continue;
    if (item.text.trim().toLowerCase() !== "/compact" || item.attachments.length > 0) return true;
    if (item.runId !== null) compactRuns.add(item.runId);
  }
  // A paged turn may have no visible prompt. Exclude only known compact commands.
  return runs.some(
    (run) => run.status !== "rolled_back" && run.startedAt !== null && !compactRuns.has(run.id),
  );
}

/**
 * The tokens a plain send into an idle thread compacts first, as web's composer does under
 * "When you return", or null when it sends as is. Web reads the same state for its "Compact and
 * send" button. A send that hands off to another conversation starts that one fresh, so only the
 * resumed one counts.
 */
export function compactBeforeSendTokens(input: {
  readonly projection: Pick<
    ThreadStructure,
    | "thread"
    | "contextTransfers"
    | "providerThreads"
    | "providerTurns"
    | "runtimeRequests"
    | "runs"
    | "visibleTurnItems"
  >;
  readonly visibleTurnItems: ReadonlyArray<{ readonly item: ThreadStructureTurnItem }>;
  readonly selection: ModelSelection;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly settings: Pick<
    ServerSettings,
    "providerInstances" | "compactIdleThreads" | "idleCompaction"
  >;
  readonly text: string;
  readonly threadIdle: boolean;
  readonly now: string;
}): number | null {
  const { projection } = input;
  const provider = input.providers.find((entry) => entry.instanceId === input.selection.instanceId);
  if (
    provider === undefined ||
    !input.threadIdle ||
    COMPACT_COMMAND_PATTERN.test(input.text) ||
    resolveIdleCompaction(input.settings, provider.instanceId) === "off" ||
    !provider.slashCommands.some((command) => command.name === "compact") ||
    resolvePendingHandoff(projection, input.selection, input.providers) !== null ||
    projection.runtimeRequests.some((request) => request.status === "pending") ||
    projection.runs.some((run) => run.status === "queued" && run.queueHeld === true) ||
    !hasCompactableHistory(projection.runs, input.visibleTurnItems) ||
    hasDismissedResumeCompaction(
      projection.runtimeRequests
        .filter((request) => request.kind === "user_input" && request.status === "resolved")
        .map((request) => ({ kind: "user-input.resolved", payload: { answers: request.answers } })),
    )
  ) {
    return null;
  }
  const activeProviderThreadId = projection.thread.activeProviderThreadId;
  const providerThread = projection.providerThreads.find(
    (thread) => thread.id === activeProviderThreadId,
  );
  const liveUsage = latestProviderTurnTokenUsage(
    projection.providerTurns.filter((turn) => turn.providerThreadId === activeProviderThreadId),
    input.selection.instanceId === projection.thread.modelSelection.instanceId ? projection : null,
    providerThread,
  );
  const contextWindow = deriveLatestContextWindowSnapshot(
    input.visibleTurnItems,
    liveUsage,
    providerThread,
  );
  return contextWindow !== null &&
    shouldOfferResumeCompaction({
      provider: provider.driver,
      usedTokens: contextWindow.usedTokens,
      updatedAt: contextWindow.updatedAt,
      promptCacheTtlMs: liveUsage?.promptCacheTtlMs,
      now: input.now,
    })
    ? contextWindow.usedTokens
    : null;
}
