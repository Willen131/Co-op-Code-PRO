import {
  deriveLatestContextWindowSnapshot,
  derivePostCompactionPendingContext,
  latestProviderTurnTokenUsage,
} from "@coop-code/client-runtime/state/context-window";
import { applyOrchestrationV2ProjectionEvent } from "@coop-code/client-runtime/state/orchestration-v2-projection";
import {
  EventId,
  NodeId,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderThreadId,
  ProviderTurnId,
  RunId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2DomainEvent,
  type OrchestrationV2ProviderThread,
  type OrchestrationV2ProviderTurn,
  type OrchestrationV2ProviderTurnTokenUsage,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
  type ThreadTokenUsageSnapshot,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import { makeThreadProjectionFixture } from "../../test-fixtures";
import {
  CONTEXT_USAGE_COLOR_CRITICAL,
  CONTEXT_USAGE_COLOR_NORMAL,
  CONTEXT_USAGE_COLOR_WARNING,
  computeContextUsagePill,
} from "./ContextUsageMiniPill";
import { deriveComposerTelemetry } from "./composerTelemetry.logic";
import { deriveComposerTelemetryDialogModel } from "./composerTelemetryDialog.logic";

const DRIVER = ProviderDriverKind.make("codex");
const INSTANCE_ID = ProviderInstanceId.make("codex");
const NODE_ID = NodeId.make("node-telemetry-1");
const ACTIVE_PT_ID = ProviderThreadId.make("provider-thread-active");
const RETIRED_PT_ID = ProviderThreadId.make("provider-thread-retired");

function makeProviderThread(
  id: ProviderThreadId,
  appThreadId: ThreadId,
  updatedAtIso: string,
  contextUsage: ThreadTokenUsageSnapshot | null = null,
): OrchestrationV2ProviderThread {
  const ts = DateTime.makeUnsafe(updatedAtIso);
  return {
    id,
    driver: DRIVER,
    providerInstanceId: INSTANCE_ID,
    providerSessionId: null,
    appThreadId,
    ownerNodeId: NODE_ID,
    nativeThreadRef: null,
    nativeConversationHeadRef: null,
    status: "active",
    firstRunOrdinal: 1,
    lastRunOrdinal: 1,
    handoffIds: [],
    forkedFrom: null,
    pendingBackgroundTasks: [],
    contextUsage,
    nativeMetadata: null,
    goal: null,
    createdAt: ts,
    updatedAt: ts,
  };
}

function makeTurn(input: {
  readonly id: string;
  readonly ordinal: number;
  readonly status: OrchestrationV2ProviderTurn["status"];
  readonly providerThreadId?: ProviderThreadId;
  readonly startedAt?: string | null;
  readonly completedAt?: string | null;
  readonly tokenUsage?: OrchestrationV2ProviderTurnTokenUsage;
}): OrchestrationV2ProviderTurn {
  return {
    id: ProviderTurnId.make(input.id),
    providerThreadId: input.providerThreadId ?? ACTIVE_PT_ID,
    nodeId: NODE_ID,
    runAttemptId: null,
    nativeTurnRef: null,
    ordinal: input.ordinal,
    status: input.status,
    startedAt: input.startedAt ? DateTime.makeUnsafe(input.startedAt) : null,
    completedAt: input.completedAt ? DateTime.makeUnsafe(input.completedAt) : null,
    ...(input.tokenUsage !== undefined ? { tokenUsage: input.tokenUsage } : {}),
  };
}

function applyTurnEvent(
  projection: OrchestrationV2ThreadProjection,
  eventId: string,
  occurredAtIso: string,
  payload: OrchestrationV2ProviderTurn,
): OrchestrationV2ThreadProjection {
  const event: OrchestrationV2DomainEvent = {
    id: EventId.make(eventId),
    type: "provider-turn.updated",
    threadId: projection.thread.id,
    driver: DRIVER,
    occurredAt: DateTime.makeUnsafe(occurredAtIso),
    payload,
  };
  const next = applyOrchestrationV2ProjectionEvent(projection, event);
  if (next === null) throw new Error("Expected updated projection");
  return next;
}

function makeBaseProjection(
  contextUsage: ThreadTokenUsageSnapshot | null = null,
  updatedAtIso = "2026-08-01T10:00:00.000Z",
): OrchestrationV2ThreadProjection {
  const base = makeThreadProjectionFixture();
  const activePt = makeProviderThread(ACTIVE_PT_ID, base.thread.id, updatedAtIso, contextUsage);
  return {
    ...base,
    thread: { ...base.thread, activeProviderThreadId: ACTIVE_PT_ID },
    providerThreads: [activePt],
  };
}

function derivePipeline(
  projection: OrchestrationV2ThreadProjection,
  nowIso = "2026-08-01T10:05:00.000Z",
) {
  const activeProviderThread =
    projection.providerThreads.find(
      (thread) => thread.id === projection.thread.activeProviderThreadId,
    ) ?? null;
  const liveTokenUsage = latestProviderTurnTokenUsage(
    projection.providerTurns,
    projection,
    activeProviderThread,
  );
  const contextWindow = deriveLatestContextWindowSnapshot(
    projection.visibleTurnItems,
    liveTokenUsage,
    activeProviderThread,
  );
  const postCompactionPending =
    contextWindow === null
      ? derivePostCompactionPendingContext(
          projection.visibleTurnItems,
          liveTokenUsage,
          activeProviderThread,
        )
      : null;
  const telemetryModel = deriveComposerTelemetry({
    runs: projection.runs,
    telemetry: projection.telemetry,
    providerTurns: projection.providerTurns,
    turnItems: projection.turnItems,
    liveTokenUsage,
    contextWindow,
    postCompactionPending,
  });
  const dialogModel = deriveComposerTelemetryDialogModel({
    model: telemetryModel,
    runs: projection.runs,
    telemetry: projection.telemetry,
    providerTurns: projection.providerTurns,
    turnItems: projection.turnItems,
    contextWindow,
    postCompactionPending,
    now: Date.parse(nowIso),
  });
  return { liveTokenUsage, contextWindow, postCompactionPending, telemetryModel, dialogModel };
}

describe("ThreadTelemetry running, failed, and interrupted lifecycle", () => {
  it("keeps an outlier's output while excluding its timing through settlement and replay", () => {
    const startedAt = "2026-08-01T10:00:00.000Z";
    const updatedAt = "2026-08-01T10:00:10.000Z";
    const baseline = applyTurnEvent(
      makeBaseProjection(),
      "baseline",
      updatedAt,
      makeTurn({
        id: "normal",
        ordinal: 1,
        status: "completed",
        startedAt,
        completedAt: updatedAt,
        tokenUsage: { usedTokens: 2_000, outputTokens: 1_000, outputDurationMs: 10_000, updatedAt },
      }),
    );
    const running = makeTurn({
      id: "outlier",
      ordinal: 2,
      status: "running",
      startedAt: updatedAt,
      tokenUsage: {
        usedTokens: 3_000,
        outputTokens: 1_600,
        outputDurationMs: 1_000,
        durationMs: 10_000,
        updatedAt: "2026-08-01T10:00:20.000Z",
      },
    });
    const live = applyTurnEvent(baseline, "running", updatedAt, running);
    const timing = {
      totalOutputTokens: 2_600,
      timedOutputTokens: 1_000,
      totalOutputDurationMs: 10_000,
      tokensPerSecondLabel: "100.0",
    };
    expect(derivePipeline(live).telemetryModel).toMatchObject(timing);
    const completedAt = "2026-08-01T10:00:20.000Z";
    const terminal = makeTurn({
      id: "outlier",
      ordinal: 2,
      status: "completed",
      startedAt: updatedAt,
      completedAt,
    });
    const settled = applyTurnEvent(live, "settled", completedAt, terminal);
    const replay = applyTurnEvent(settled, "duplicate", completedAt, terminal);
    expect(replay.telemetry).toMatchObject({
      totalOutputTokens: 2_600,
      timedOutputTokens: 1_000,
      totalOutputDurationMs: 10_000,
    });
    const { telemetryModel, dialogModel } = derivePipeline(replay);
    expect(telemetryModel).toMatchObject(timing);
    expect(dialogModel.metricStrip.recentSpeedSeries).toEqual([100, null]);
    expect(dialogModel.turnTrends[1]).toMatchObject({
      outputTokens: 1_600,
      outputDurationMs: null,
    });
  });

  it("preserves running tokenUsage on failed transition without double-counting and applies late failed updates", () => {
    const runningUsage: OrchestrationV2ProviderTurnTokenUsage = {
      usedTokens: 48_000,
      maxTokens: 200_000,
      inputTokens: 45_000,
      cachedInputTokens: 30_000,
      outputTokens: 3_000,
      outputDurationMs: 15_000,
      updatedAt: "2026-08-01T10:00:15.000Z",
    };
    const runningTurn = makeTurn({
      id: "turn-1",
      ordinal: 1,
      status: "running",
      startedAt: "2026-08-01T10:00:00.000Z",
      tokenUsage: runningUsage,
    });

    const pRunning = applyTurnEvent(
      makeBaseProjection(),
      "evt-1",
      "2026-08-01T10:00:15.000Z",
      runningTurn,
    );
    const duringRunning = derivePipeline(pRunning, "2026-08-01T10:00:15.000Z");

    expect(duringRunning.contextWindow).toMatchObject({
      usedTokens: 48_000,
      maxTokens: 200_000,
      usedPercentage: 24,
      remainingTokens: 152_000,
    });
    expect(duringRunning.telemetryModel).toMatchObject({
      visible: true,
      turnCount: 1,
      totalInputTokens: 45_000,
      totalCachedInputTokens: 30_000,
      totalOutputTokens: 3_000,
      totalTokens: 48_000,
      tokensPerSecondLabel: "200.0",
      cacheHitRateLabel: "66.7%",
    });
    expect(duringRunning.telemetryModel.contextUsage?.label).toBe("24%");

    // Failed terminal event omits tokenUsage; reducer preserves running usage and folds it once.
    const { tokenUsage: _omitted, ...failedWithoutUsage } = runningTurn;
    const pFailed = applyTurnEvent(pRunning, "evt-2", "2026-08-01T10:00:20.000Z", {
      ...failedWithoutUsage,
      status: "failed",
      completedAt: DateTime.makeUnsafe("2026-08-01T10:00:20.000Z"),
    });
    const afterFailed = derivePipeline(pFailed, "2026-08-01T10:00:20.000Z");

    expect(pFailed.providerTurns[0]?.tokenUsage).toEqual(runningUsage);
    expect(afterFailed.contextWindow?.usedTokens).toBe(48_000);
    expect(afterFailed.telemetryModel.turnCount).toBe(1);
    expect(afterFailed.telemetryModel.totalTokens).toBe(48_000);
    expect(afterFailed.telemetryModel.contextUsage?.label).toBe("24%");
    expect(afterFailed.dialogModel.header.status).toBe("error");
    expect(afterFailed.dialogModel.anomalies.counts.failed).toBe(1);
    expect(afterFailed.dialogModel.turnTrends[0]?.usedTokens).toBe(48_000);
    expect(afterFailed.dialogModel.metricStrip.recentSpeedSeries).toEqual([]);

    // Late usage update on the already-failed turn applies the exact delta without resetting totals.
    const lateFailedUsage: OrchestrationV2ProviderTurnTokenUsage = {
      usedTokens: 52_000,
      maxTokens: 200_000,
      inputTokens: 47_000,
      cachedInputTokens: 32_000,
      outputTokens: 5_000,
      outputDurationMs: 20_000,
      updatedAt: "2026-08-01T10:00:25.000Z",
    };
    const pLateFailed = applyTurnEvent(pFailed, "evt-3", "2026-08-01T10:00:25.000Z", {
      ...failedWithoutUsage,
      status: "failed",
      completedAt: DateTime.makeUnsafe("2026-08-01T10:00:20.000Z"),
      tokenUsage: lateFailedUsage,
    });
    const afterLateFailed = derivePipeline(pLateFailed, "2026-08-01T10:00:25.000Z");

    expect(afterLateFailed.contextWindow?.usedTokens).toBe(52_000);
    expect(afterLateFailed.telemetryModel).toMatchObject({
      turnCount: 1,
      totalInputTokens: 47_000,
      totalCachedInputTokens: 32_000,
      totalOutputTokens: 5_000,
      totalTokens: 52_000,
      tokensPerSecondLabel: "250.0",
    });
    expect(afterLateFailed.telemetryModel.contextUsage?.label).toBe("26%");
  });

  it("keeps live contextUsage across interrupted and cancelled turns and blocks double-count on retry", () => {
    const runningUsage: OrchestrationV2ProviderTurnTokenUsage = {
      usedTokens: 132_000,
      maxTokens: 200_000,
      inputTokens: 130_000,
      cachedInputTokens: 65_000,
      outputTokens: 2_000,
      outputDurationMs: 10_000,
      updatedAt: "2026-08-01T10:01:00.000Z",
    };
    const runningTurn = makeTurn({
      id: "turn-int-1",
      ordinal: 1,
      status: "running",
      startedAt: "2026-08-01T10:00:50.000Z",
      tokenUsage: runningUsage,
    });
    const pRunning = applyTurnEvent(
      makeBaseProjection(),
      "evt-int-1",
      "2026-08-01T10:01:00.000Z",
      runningTurn,
    );
    const { tokenUsage: _omitted, ...settledBase } = runningTurn;
    const pInterrupted = applyTurnEvent(pRunning, "evt-int-2", "2026-08-01T10:01:05.000Z", {
      ...settledBase,
      status: "interrupted",
      completedAt: DateTime.makeUnsafe("2026-08-01T10:01:05.000Z"),
    });
    const afterInterrupted = derivePipeline(pInterrupted, "2026-08-01T10:01:05.000Z");

    expect(afterInterrupted.contextWindow?.usedTokens).toBe(132_000);
    expect(afterInterrupted.telemetryModel.turnCount).toBe(1);
    expect(afterInterrupted.telemetryModel.totalTokens).toBe(132_000);
    expect(afterInterrupted.telemetryModel.contextUsage).toMatchObject({
      label: "66%",
      tone: "warning",
      fillColor: CONTEXT_USAGE_COLOR_WARNING,
    });
    expect(afterInterrupted.dialogModel.header.status).toBe("idle");
    expect(afterInterrupted.dialogModel.anomalies.counts.interrupted).toBe(1);

    // Starting turn-2 before it reports usage must preserve context at 66% without doubling tokens.
    const pRetryRunning = applyTurnEvent(
      pInterrupted,
      "evt-int-3",
      "2026-08-01T10:01:10.000Z",
      makeTurn({
        id: "turn-int-2",
        ordinal: 2,
        status: "running",
        startedAt: "2026-08-01T10:01:10.000Z",
      }),
    );
    const duringRetry = derivePipeline(pRetryRunning, "2026-08-01T10:01:10.000Z");

    expect(duringRetry.contextWindow?.usedTokens).toBe(132_000);
    expect(duringRetry.telemetryModel.turnCount).toBe(2);
    expect(duringRetry.telemetryModel.totalInputTokens).toBe(130_000);
    expect(duringRetry.telemetryModel.totalOutputTokens).toBe(2_000);
    expect(duringRetry.telemetryModel.contextUsage?.label).toBe("66%");

    // Cancelled turns follow the same settled path without double-counting when followed by a new turn.
    const pCancelled = applyTurnEvent(pRunning, "evt-can-2", "2026-08-01T10:01:06.000Z", {
      ...settledBase,
      status: "cancelled",
      completedAt: DateTime.makeUnsafe("2026-08-01T10:01:06.000Z"),
    });
    const pAfterCancel = applyTurnEvent(
      pCancelled,
      "evt-can-3",
      "2026-08-01T10:01:12.000Z",
      makeTurn({ id: "turn-can-2", ordinal: 2, status: "pending" }),
    );
    const duringCancelRetry = derivePipeline(pAfterCancel, "2026-08-01T10:01:12.000Z");

    expect(duringCancelRetry.telemetryModel.turnCount).toBe(2);
    expect(duringCancelRetry.telemetryModel.totalTokens).toBe(132_000);
    expect(duringCancelRetry.dialogModel.anomalies.counts.interrupted).toBe(1);
  });

  it("inherits auto-compact limits from providerThread.contextUsage when a running turn reports partial usage", () => {
    const providerUsage: ThreadTokenUsageSnapshot = {
      usedTokens: 120_000,
      maxTokens: 1_000_000,
      autoCompactThreshold: 500_000,
      autoCompactThresholdSource: "observed",
      compactsAutomatically: true,
      lastInputTokens: 118_000,
      lastCachedInputTokens: 90_000,
      lastOutputTokens: 2_000,
    };
    const pIdle = makeBaseProjection(providerUsage, "2026-08-01T10:00:00.000Z");
    const idleState = derivePipeline(pIdle);

    expect(idleState.contextWindow).toMatchObject({
      usedTokens: 120_000,
      maxTokens: 1_000_000,
      autoCompactThreshold: 500_000,
      autoCompactThresholdSource: "observed",
      lastInputTokens: 118_000,
      lastCachedInputTokens: 90_000,
      lastOutputTokens: 2_000,
    });
    expect(idleState.telemetryModel.contextUsage).toMatchObject({
      label: "24%",
      tone: "normal",
      fillColor: CONTEXT_USAGE_COLOR_NORMAL,
    });

    const pStreaming = applyTurnEvent(
      pIdle,
      "evt-stream-1",
      "2026-08-01T10:02:00.000Z",
      makeTurn({
        id: "turn-stream-1",
        ordinal: 1,
        status: "running",
        tokenUsage: {
          usedTokens: 430_000,
          inputTokens: 425_000,
          outputTokens: 5_000,
          updatedAt: "2026-08-01T10:02:00.000Z",
        },
      }),
    );
    const streamingState = derivePipeline(pStreaming, "2026-08-01T10:02:00.000Z");

    expect(streamingState.contextWindow).toMatchObject({
      usedTokens: 430_000,
      maxTokens: 1_000_000,
      autoCompactThreshold: 500_000,
      autoCompactThresholdSource: "observed",
    });
    expect(streamingState.telemetryModel.contextUsage).toMatchObject({
      label: "86%",
      tone: "critical",
      fillColor: CONTEXT_USAGE_COLOR_CRITICAL,
      budgetTokens: 500_000,
    });
  });

  it("keeps postCompactionPending active across failed or interrupted turns until newer usage arrives", () => {
    const staleFailedUsage: OrchestrationV2ProviderTurnTokenUsage = {
      usedTokens: 480_000,
      maxTokens: 1_000_000,
      autoCompactThreshold: 500_000,
      autoCompactThresholdSource: "observed",
      updatedAt: "2026-08-01T10:00:00.000Z",
    };
    const compactionItem: OrchestrationV2TurnItem = {
      id: TurnItemId.make("compact-1"),
      threadId: ThreadId.make("thread-test"),
      runId: null,
      nodeId: null,
      providerThreadId: ACTIVE_PT_ID,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 1,
      status: "completed",
      title: null,
      startedAt: null,
      completedAt: DateTime.makeUnsafe("2026-08-01T10:01:00.000Z"),
      updatedAt: DateTime.makeUnsafe("2026-08-01T10:01:00.000Z"),
      type: "compaction",
      driver: DRIVER,
      beforeTokenCount: 480_000,
    };
    const base = makeBaseProjection();
    const pendingProjection: OrchestrationV2ThreadProjection = {
      ...base,
      providerTurns: [
        makeTurn({ id: "turn-pre", ordinal: 1, status: "failed", tokenUsage: staleFailedUsage }),
        makeTurn({ id: "turn-post", ordinal: 2, status: "interrupted" }),
      ],
      visibleTurnItems: [
        {
          position: 0,
          visibility: "local",
          sourceThreadId: base.thread.id,
          sourceItemId: compactionItem.id,
          item: compactionItem,
        },
      ],
    };

    const pending = derivePipeline(pendingProjection, "2026-08-01T10:01:30.000Z");
    expect(pending.contextWindow).toBeNull();
    expect(pending.postCompactionPending).toMatchObject({
      status: "compacted_pending",
      beforeTokenCount: 480_000,
      maxTokens: 1_000_000,
      autoCompactThreshold: 500_000,
    });
    expect(pending.telemetryModel.contextUsage).toBeNull();
    expect(pending.telemetryModel.postCompactionPending?.beforeTokenCount).toBe(480_000);

    const pRecovered = applyTurnEvent(
      pendingProjection,
      "evt-post-usage",
      "2026-08-01T10:02:00.000Z",
      makeTurn({
        id: "turn-post-2",
        ordinal: 3,
        status: "running",
        tokenUsage: {
          usedTokens: 42_000,
          maxTokens: 1_000_000,
          updatedAt: "2026-08-01T10:02:00.000Z",
        },
      }),
    );
    const recovered = derivePipeline(pRecovered, "2026-08-01T10:02:00.000Z");
    expect(recovered.contextWindow?.usedTokens).toBe(42_000);
    expect(recovered.postCompactionPending).toBeNull();
    expect(recovered.telemetryModel.postCompactionPending).toBeNull();
    expect(recovered.telemetryModel.contextUsage?.usedTokens).toBe(42_000);
  });

  it("ignores rolled-back turns, retired provider threads, and non-finite usage payloads", () => {
    const rolledBackUsage: OrchestrationV2ProviderTurnTokenUsage = {
      usedTokens: 90_000,
      maxTokens: 200_000,
      inputTokens: 85_000,
      outputTokens: 5_000,
      outputDurationMs: 2_000,
      updatedAt: "2026-08-01T10:03:00.000Z",
    };
    const rolledBackModel = deriveComposerTelemetry({
      runs: [{ id: RunId.make("run-rb"), status: "rolled_back" }],
      providerTurns: [
        {
          id: ProviderTurnId.make("turn-rb"),
          runId: RunId.make("run-rb"),
          status: "failed",
          ordinal: 1,
          tokenUsage: rolledBackUsage,
        },
      ],
      liveTokenUsage: rolledBackUsage,
    });
    expect(rolledBackModel.visible).toBe(false);
    expect(rolledBackModel.turnCount).toBe(0);
    expect(rolledBackModel.totalTokens).toBe(0);

    const retiredLive = latestProviderTurnTokenUsage(
      [
        makeTurn({
          id: "turn-retired",
          ordinal: 2,
          status: "failed",
          providerThreadId: RETIRED_PT_ID,
          tokenUsage: {
            usedTokens: 190_000,
            maxTokens: 200_000,
            updatedAt: "2026-08-01T10:04:00.000Z",
          },
        }),
        makeTurn({
          id: "turn-active",
          ordinal: 1,
          status: "interrupted",
          providerThreadId: ACTIVE_PT_ID,
          tokenUsage: {
            usedTokens: 15_000,
            maxTokens: 200_000,
            updatedAt: "2026-08-01T10:02:00.000Z",
          },
        }),
      ],
      null,
      { id: ACTIVE_PT_ID, contextUsage: null },
    );
    expect(retiredLive?.usedTokens).toBe(15_000);

    expect(computeContextUsagePill(Number.NaN, 200_000)).toMatchObject({
      hasRatio: false,
      ratio: 0,
      percent: 0,
      label: "–",
      tone: "normal",
    });
    expect(computeContextUsagePill(-500, 200_000)).toMatchObject({
      hasRatio: false,
      label: "–",
    });
    expect(computeContextUsagePill(50_000, 0)).toMatchObject({
      hasRatio: false,
      label: "50k",
    });

    const malformedModel = deriveComposerTelemetry({
      telemetry: {
        turnCount: 1,
        stepCount: 1,
        totalInputTokens: Number.NaN,
        totalCachedInputTokens: Number.POSITIVE_INFINITY,
        totalOutputTokens: -10,
        totalOutputDurationMs: Number.NaN,
      },
      contextWindow: {
        usedTokens: Number.NaN,
        maxTokens: -200_000,
      },
    });
    expect(malformedModel.totalTokens).toBe(0);
    expect(malformedModel.totalTokensLabel).toBeNull();
    expect(malformedModel.cacheHitRateLabel).toBeNull();
    expect(malformedModel.tokensPerSecondLabel).toBeNull();
    expect(malformedModel.contextUsage).toBeNull();
    expect(malformedModel.contextUsedOnlyTokens).toBeNull();
  });
});
