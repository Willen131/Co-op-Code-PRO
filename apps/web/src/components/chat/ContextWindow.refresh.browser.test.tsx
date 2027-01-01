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
import { page } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { makeThreadProjectionFixture } from "../../test-fixtures";
import { ComposerTelemetryBar } from "./ComposerTelemetryBar";
import { INSPECTOR_SECTIONS_STORAGE_KEY, writeInspectorSectionOpen } from "./inspectorSectionState";
import { ThreadDetailsContext } from "./ThreadDetailsUsage";

const DRIVER = ProviderDriverKind.make("codex");
const INSTANCE_ID = ProviderInstanceId.make("codex");
const NODE_ID = NodeId.make("node-ctx-1");
const ACTIVE_PT_ID = ProviderThreadId.make("provider-thread-ctx");

function makeProjection(
  contextUsage: ThreadTokenUsageSnapshot | null = null,
  updatedAtIso = "2026-08-01T10:00:00.000Z",
): OrchestrationV2ThreadProjection {
  const base = makeThreadProjectionFixture();
  const ts = DateTime.makeUnsafe(updatedAtIso);
  const providerThread: OrchestrationV2ProviderThread = {
    id: ACTIVE_PT_ID,
    driver: DRIVER,
    providerInstanceId: INSTANCE_ID,
    providerSessionId: null,
    appThreadId: base.thread.id,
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
  return {
    ...base,
    thread: { ...base.thread, activeProviderThreadId: ACTIVE_PT_ID },
    providerThreads: [providerThread],
  };
}

function makeTurn(input: {
  readonly id: string;
  readonly ordinal: number;
  readonly status: OrchestrationV2ProviderTurn["status"];
  readonly startedAt?: string | null;
  readonly completedAt?: string | null;
  readonly tokenUsage?: OrchestrationV2ProviderTurnTokenUsage;
}): OrchestrationV2ProviderTurn {
  return {
    id: ProviderTurnId.make(input.id),
    providerThreadId: ACTIVE_PT_ID,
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

function ContextTelemetryHarness({
  projection,
}: {
  readonly projection: OrchestrationV2ThreadProjection;
}) {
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

  return (
    <div>
      <ThreadDetailsContext
        usage={contextWindow}
        details={{
          providerInstanceId: INSTANCE_ID,
          providers: [],
          sources: [],
          contextWindow,
          postCompactionPending,
        }}
      />
      <ComposerTelemetryBar
        runs={projection.runs}
        telemetry={projection.telemetry}
        providerTurns={projection.providerTurns}
        turnItems={projection.turnItems}
        liveTokenUsage={liveTokenUsage}
        contextWindow={contextWindow}
        postCompactionPending={postCompactionPending}
      />
    </div>
  );
}

function openContextSection() {
  const key = INSPECTOR_SECTIONS_STORAGE_KEY;
  const previous = localStorage.getItem(key);
  writeInspectorSectionOpen("context", true);
  return {
    [Symbol.dispose]() {
      if (previous === null) localStorage.removeItem(key);
      else localStorage.setItem(key, previous);
    },
  };
}

describe("ContextWindow and ComposerTelemetryBar live refresh", () => {
  it("refreshes both panels from running to failed without dropping or doubling usage and applies late failed updates", async () => {
    using _section = openContextSection();
    const runningTurn = makeTurn({
      id: "turn-1",
      ordinal: 1,
      status: "running",
      startedAt: "2026-08-01T10:00:00.000Z",
      tokenUsage: {
        usedTokens: 48_000,
        maxTokens: 200_000,
        inputTokens: 45_000,
        cachedInputTokens: 30_000,
        outputTokens: 3_000,
        outputDurationMs: 15_000,
        updatedAt: "2026-08-01T10:00:15.000Z",
      },
    });
    const pRunning = applyTurnEvent(
      makeProjection(),
      "evt-1",
      "2026-08-01T10:00:15.000Z",
      runningTurn,
    );

    await using screen = await render(<ContextTelemetryHarness projection={pRunning} />, {
      router: false,
    });
    const contextRegion = page.getByRole("region", { name: "Context" });
    const telemetryBar = page.getByLabelText("Session telemetry");

    await expect.element(contextRegion.getByText("24% used")).toBeVisible();
    await expect.element(contextRegion.getByText("48K / 200K")).toBeVisible();
    await expect.element(telemetryBar.getByText(/1 turn/)).toBeVisible();
    await expect.element(telemetryBar.getByText("48K tok")).toBeVisible();
    await expect.element(telemetryBar.getByText("200.0 tok/s")).toBeVisible();
    await expect.element(telemetryBar.getByText("Cache 66.7%")).toBeVisible();
    await expect.element(telemetryBar.getByText("24%", { exact: true })).toBeVisible();

    // Terminal failure without tokenUsage retains prior usage in both surfaces.
    const { tokenUsage: _omitted, ...failedBase } = runningTurn;
    const pFailed = applyTurnEvent(pRunning, "evt-2", "2026-08-01T10:00:20.000Z", {
      ...failedBase,
      status: "failed",
      completedAt: DateTime.makeUnsafe("2026-08-01T10:00:20.000Z"),
    });
    await screen.rerender(<ContextTelemetryHarness projection={pFailed} />);

    await expect.element(contextRegion.getByText("24% used")).toBeVisible();
    await expect.element(contextRegion.getByText("48K / 200K")).toBeVisible();
    await expect.element(telemetryBar.getByText("48K tok")).toBeVisible();
    await expect.element(telemetryBar.getByText("24%", { exact: true })).toBeVisible();

    // Late failed report refreshes both context usage percentage and critical styling.
    const pLateFailed = applyTurnEvent(pFailed, "evt-3", "2026-08-01T10:00:25.000Z", {
      ...failedBase,
      status: "failed",
      completedAt: DateTime.makeUnsafe("2026-08-01T10:00:20.000Z"),
      tokenUsage: {
        usedTokens: 170_000,
        maxTokens: 200_000,
        inputTokens: 165_000,
        cachedInputTokens: 99_000,
        outputTokens: 5_000,
        outputDurationMs: 20_000,
        updatedAt: "2026-08-01T10:00:25.000Z",
      },
    });
    await screen.rerender(<ContextTelemetryHarness projection={pLateFailed} />);

    await expect.element(contextRegion.getByText("85% used")).toBeVisible();
    await expect.element(contextRegion.getByText("170K / 200K")).toBeVisible();
    await expect.element(telemetryBar.getByText("170K tok")).toBeVisible();
    await expect.element(telemetryBar.getByText("85%", { exact: true })).toBeVisible();
  });

  it("preserves estimated usage across interrupted turns and avoids double-counting when a retry starts", async () => {
    using _section = openContextSection();
    const runningTurn = makeTurn({
      id: "turn-int-1",
      ordinal: 1,
      status: "running",
      startedAt: "2026-08-01T10:01:00.000Z",
      tokenUsage: {
        usedTokens: 132_000,
        estimated: true,
        maxTokens: 200_000,
        inputTokens: 130_000,
        cachedInputTokens: 65_000,
        outputTokens: 2_000,
        outputDurationMs: 10_000,
        updatedAt: "2026-08-01T10:01:10.000Z",
      },
    });
    const pRunning = applyTurnEvent(
      makeProjection(),
      "evt-int-1",
      "2026-08-01T10:01:10.000Z",
      runningTurn,
    );

    await using screen = await render(<ContextTelemetryHarness projection={pRunning} />, {
      router: false,
    });
    const contextRegion = page.getByRole("region", { name: "Context" });
    const telemetryBar = page.getByLabelText("Session telemetry");

    await expect.element(contextRegion.getByText("≈66% used")).toBeVisible();
    await expect.element(contextRegion.getByText("≈132K / 200K")).toBeVisible();
    await expect.element(telemetryBar.getByText("≈66%", { exact: true })).toBeVisible();
    await expect.element(telemetryBar.getByText("132K tok")).toBeVisible();

    const { tokenUsage: _omitted, ...interruptedBase } = runningTurn;
    const pInterrupted = applyTurnEvent(pRunning, "evt-int-2", "2026-08-01T10:01:15.000Z", {
      ...interruptedBase,
      status: "interrupted",
      completedAt: DateTime.makeUnsafe("2026-08-01T10:01:15.000Z"),
    });
    await screen.rerender(<ContextTelemetryHarness projection={pInterrupted} />);

    await expect.element(contextRegion.getByText("≈66% used")).toBeVisible();
    await expect.element(telemetryBar.getByText("132K tok")).toBeVisible();

    const pRetry = applyTurnEvent(
      pInterrupted,
      "evt-int-3",
      "2026-08-01T10:01:20.000Z",
      makeTurn({
        id: "turn-int-2",
        ordinal: 2,
        status: "running",
        startedAt: "2026-08-01T10:01:20.000Z",
      }),
    );
    await screen.rerender(<ContextTelemetryHarness projection={pRetry} />);

    await expect.element(contextRegion.getByText("≈66% used")).toBeVisible();
    await expect.element(telemetryBar.getByText(/2 turns/)).toBeVisible();
    await expect.element(telemetryBar.getByText("132K tok")).toBeVisible();
    await expect.element(telemetryBar.getByText("≈66%", { exact: true })).toBeVisible();
  });

  it("renders providerThread.contextUsage last-turn details and refreshes when a running turn reports usage", async () => {
    using _section = openContextSection();
    const pIdle = makeProjection(
      {
        usedTokens: 60_000,
        maxTokens: 200_000,
        lastInputTokens: 58_000,
        lastCachedInputTokens: 40_000,
        lastOutputTokens: 2_000,
      },
      "2026-08-01T10:00:00.000Z",
    );

    await using screen = await render(<ContextTelemetryHarness projection={pIdle} />, {
      router: false,
    });
    const contextRegion = page.getByRole("region", { name: "Context" });
    const telemetryBar = page.getByLabelText("Session telemetry");

    await expect.element(contextRegion.getByText("30% used")).toBeVisible();
    await expect.element(contextRegion.getByText("60K / 200K")).toBeVisible();
    await expect.element(contextRegion.getByText("Last turn")).toBeVisible();
    await expect.element(contextRegion.getByText("58K")).toBeVisible();
    await expect.element(telemetryBar.getByText("30%", { exact: true })).toBeVisible();

    // Live running tokenUsage refreshes both surfaces and inherits maxTokens from providerThread.
    const pStreaming = applyTurnEvent(
      pIdle,
      "evt-stream-1",
      "2026-08-01T10:02:00.000Z",
      makeTurn({
        id: "turn-stream-1",
        ordinal: 1,
        status: "running",
        tokenUsage: {
          usedTokens: 140_000,
          inputTokens: 138_000,
          outputTokens: 2_000,
          updatedAt: "2026-08-01T10:02:00.000Z",
        },
      }),
    );
    await screen.rerender(<ContextTelemetryHarness projection={pStreaming} />);

    await expect.element(contextRegion.getByText("70% used")).toBeVisible();
    await expect.element(contextRegion.getByText("140K / 200K")).toBeVisible();
    await expect.element(telemetryBar.getByText("70%", { exact: true })).toBeVisible();
  });

  it("keeps post-compaction pending across failed turns, avoids fake percentages without maxTokens, and hides bar when empty", async () => {
    using _section = openContextSection();
    const base = makeProjection();
    const compactionItem: OrchestrationV2TurnItem = {
      id: TurnItemId.make("compact-browser-1"),
      threadId: base.thread.id,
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
      beforeTokenCount: 180_000,
    };
    const pPending: OrchestrationV2ThreadProjection = {
      ...base,
      providerTurns: [
        makeTurn({
          id: "turn-pre-compact",
          ordinal: 1,
          status: "failed",
          tokenUsage: {
            usedTokens: 180_000,
            maxTokens: 200_000,
            updatedAt: "2026-08-01T10:00:30.000Z",
          },
        }),
        makeTurn({
          id: "turn-post-interrupted",
          ordinal: 2,
          status: "interrupted",
        }),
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

    await using screen = await render(<ContextTelemetryHarness projection={pPending} />, {
      router: false,
    });
    const contextRegion = page.getByRole("region", { name: "Context" });
    const telemetryBar = page.getByLabelText("Session telemetry");

    await expect.element(contextRegion.getByText("Compacted", { exact: true })).toBeVisible();
    await expect.element(contextRegion.getByText("Compacted / 200K")).toBeVisible();
    await expect
      .element(contextRegion.getByText("Context usage updates after the next reply."))
      .toBeVisible();
    await expect.element(contextRegion.getByText("0% used")).not.toBeInTheDocument();
    await expect.element(telemetryBar.getByText("Compacted", { exact: true })).toBeVisible();
    await expect.element(telemetryBar.getByText("Compacted 1x")).toBeVisible();
    await expect.element(telemetryBar.getByText("0%", { exact: true })).not.toBeInTheDocument();

    // Unknown maxTokens after compaction must show raw token count, never a fake percentage.
    const pUsedOnly = applyTurnEvent(
      pPending,
      "evt-used-only",
      "2026-08-01T10:02:00.000Z",
      makeTurn({
        id: "turn-used-only",
        ordinal: 3,
        status: "running",
        tokenUsage: {
          usedTokens: 42_000,
          maxTokens: null,
          updatedAt: "2026-08-01T10:02:00.000Z",
        },
      }),
    );
    await screen.rerender(<ContextTelemetryHarness projection={pUsedOnly} />);

    await expect.element(contextRegion.getByText("42K", { exact: true }).first()).toBeVisible();
    await expect.element(contextRegion.getByLabelText("Used: 42000 tokens (–)")).toBeVisible();
    await expect.element(contextRegion.getByText("Context window size unavailable")).toBeVisible();
    await expect
      .element(contextRegion.getByText("You can set the limit in model settings."))
      .toBeVisible();
    await expect.element(contextRegion.getByText(/% used/)).not.toBeInTheDocument();
    await expect.element(telemetryBar.getByText("Context 42K")).toBeVisible();
    await expect
      .element(telemetryBar.getByText("Compacted", { exact: true }))
      .not.toBeInTheDocument();

    // Empty projection renders placeholder dashes in Context and hides the telemetry bar.
    await screen.rerender(<ContextTelemetryHarness projection={makeProjection()} />);

    await expect.element(contextRegion.getByText("–").first()).toBeVisible();
    await expect.element(page.getByLabelText("Session telemetry")).not.toBeInTheDocument();
  });
});
