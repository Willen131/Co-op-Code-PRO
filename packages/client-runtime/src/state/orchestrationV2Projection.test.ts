import { describe, expect, it } from "vite-plus/test";
import {
  type ThreadPullRequestLink,
  type OrchestrationV2DomainEvent,
  type OrchestrationV2Run,
  type OrchestrationV2ProviderThread,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
  EventId,
  MessageId,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  NodeId,
  ProviderThreadId,
  ProviderTurnId,
  RunAttemptId,
  RunId,
  ThreadId,
  TurnItemId,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";

import {
  applyOrchestrationV2ProjectionEvent,
  applyOrchestrationV2ProjectionEvents,
  getProjectionArrayReplacementIndex,
  providerTurnTelemetryUsage,
} from "./orchestrationV2Projection.ts";

const now = DateTime.makeUnsafe("2026-06-20T00:00:00.000Z");
const threadId = ThreadId.make("thread-reducer");
const runId = RunId.make("run-reducer");
const run = {
  id: runId,
  threadId,
  ordinal: 1,
  providerInstanceId: ProviderInstanceId.make("codex"),
  modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.4" },
  providerThreadId: null,
  userMessageId: MessageId.make("message-reducer"),
  rootNodeId: null,
  activeAttemptId: null,
  status: "completed",
  requestedAt: now,
  startedAt: now,
  completedAt: now,
  checkpointId: null,
  contextHandoffId: null,
} satisfies OrchestrationV2Run;

function commandItem(id: string, output = "done", ordinal = 1): OrchestrationV2TurnItem {
  return {
    id: TurnItemId.make(id),
    threadId,
    runId,
    nodeId: null,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal,
    status: "completed",
    title: null,
    startedAt: now,
    completedAt: now,
    updatedAt: now,
    type: "command_execution",
    input: "pwd",
    output,
    exitCode: 0,
  };
}
const emptyProjection = {
  thread: {
    id: threadId,
    projectId: ProjectId.make("project-reducer"),
    title: "Reducer",
    providerInstanceId: ProviderInstanceId.make("codex"),
    modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.4" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    activeProviderThreadId: null,
    lineage: { rootThreadId: threadId, parentThreadId: null, relationshipToParent: null },
    forkedFrom: null,
    createdBy: "user",
    creationSource: "web",
    createdAt: now,
    updatedAt: now,
    archivedAt: null,
    settledOverride: null,
    settledAt: null,
    lastVisitedAt: null,
    deletedAt: null,
  },
  runs: [],
  attempts: [],
  nodes: [],
  subagents: [],
  providerSessions: [],
  providerThreads: [],
  providerTurns: [],
  runtimeRequests: [],
  messages: [],
  plans: [],
  turnItems: [],
  checkpointScopes: [],
  checkpoints: [],
  contextHandoffs: [],
  contextTransfers: [],
  visibleTurnItems: [],
  updatedAt: now,
} as OrchestrationV2ThreadProjection;

describe("applyOrchestrationV2ProjectionEvent", () => {
  it("applies a compact PR sync without replacing other links or thread metadata", () => {
    const link = (number: number): ThreadPullRequestLink => ({
      host: "github.com",
      repository: "example/coop",
      number,
      url: `https://github.com/example/coop/pull/${number}`,
      source: "manual",
      linkedAt: DateTime.formatIso(now),
      snapshot: null,
      stack: null,
    });
    const links = [link(1), link(2)];
    const projection = {
      ...emptyProjection,
      thread: { ...emptyProjection.thread, pullRequests: links },
    };
    const updated = { ...links[1]!, source: "agent" as const };
    const next = applyOrchestrationV2ProjectionEvent(projection, {
      id: "compact-sync" as OrchestrationV2DomainEvent["id"],
      type: "thread.pull-request-link-updated",
      threadId,
      occurredAt: now,
      payload: updated,
    });
    expect(next?.thread).toEqual({ ...projection.thread, pullRequests: [links[0], updated] });
    expect(next?.thread.pullRequests?.[0]).toBe(links[0]);
  });

  it("keeps live token usage when the terminal provider turn omits it", () => {
    const providerTurnId = ProviderTurnId.make("provider-turn-reducer");
    const running = {
      id: providerTurnId,
      providerThreadId: ProviderThreadId.make("provider-thread-reducer"),
      nodeId: NodeId.make("provider-node-reducer"),
      runAttemptId: null,
      nativeTurnRef: null,
      ordinal: 1,
      status: "running" as const,
      startedAt: now,
      completedAt: null,
      tokenUsage: {
        usedTokens: 50_000,
        maxTokens: 200_000,
        updatedAt: "2026-08-29T00:00:00.000Z",
      },
    };
    const projection = { ...emptyProjection, providerTurns: [running] };
    const event = {
      id: "event-provider-turn-terminal",
      type: "provider-turn.updated",
      threadId,
      driver: "codex",
      occurredAt: now,
      payload: {
        ...running,
        status: "completed",
        completedAt: now,
        tokenUsage: undefined,
      },
    } as OrchestrationV2DomainEvent;

    const next = applyOrchestrationV2ProjectionEvent(projection, event);

    expect(next?.providerTurns[0]?.status).toBe("completed");
    expect(next?.providerTurns[0]?.tokenUsage).toEqual(running.tokenUsage);
  });

  it("applies thread lifecycle payloads instead of leaving stale metadata", () => {
    const archivedAt = DateTime.makeUnsafe("2026-06-20T01:00:00.000Z");
    const event = {
      id: "event-archive",
      type: "thread.archived",
      threadId,
      occurredAt: archivedAt,
      payload: { ...emptyProjection.thread, archivedAt, updatedAt: archivedAt },
    } as OrchestrationV2DomainEvent;

    const next = applyOrchestrationV2ProjectionEvent(emptyProjection, event);
    expect(next?.thread.archivedAt).toEqual(archivedAt);
    expect(next?.updatedAt).toEqual(archivedAt);
  });

  it("preserves visible row identity when run updates do not change membership", () => {
    const item = commandItem("item-stable");
    const visibleTurnItems = [
      {
        position: 0,
        visibility: "local" as const,
        sourceThreadId: threadId,
        sourceItemId: item.id,
        item,
      },
    ];
    const projection = {
      ...emptyProjection,
      runs: [run],
      turnItems: [item],
      visibleTurnItems,
    };
    const event = {
      id: "event-run-update",
      type: "run.updated",
      threadId,
      runId,
      occurredAt: now,
      payload: { ...run, status: "completed" },
    } as OrchestrationV2DomainEvent;

    const next = applyOrchestrationV2ProjectionEvent(projection, event);
    expect(next?.visibleTurnItems).toBe(visibleTurnItems);
    expect(next?.visibleTurnItems[0]).toBe(visibleTurnItems[0]);
  });

  it("replaces only the updated visible item and retains its deferred work cursor", () => {
    const deferredWork = { cursor: "remaining-work", itemCount: 100, lastOrdinal: 101 };
    const first = { ...commandItem("item-first", "first"), deferredWork };
    const second = commandItem("item-second", "second");
    const firstRow = {
      position: 0,
      visibility: "local" as const,
      sourceThreadId: threadId,
      sourceItemId: first.id,
      item: first,
    };
    const secondRow = {
      position: 1,
      visibility: "local" as const,
      sourceThreadId: threadId,
      sourceItemId: second.id,
      item: second,
    };
    const updated = commandItem("item-first", "streamed output");
    const projection = {
      ...emptyProjection,
      runs: [run],
      turnItems: [first, second],
      visibleTurnItems: [firstRow, secondRow],
    };
    const event = {
      id: "event-item-update",
      type: "turn-item.updated",
      threadId,
      runId,
      occurredAt: now,
      payload: updated,
    } as OrchestrationV2DomainEvent;

    const next = applyOrchestrationV2ProjectionEvent(projection, event);
    expect(next?.visibleTurnItems[0]?.item.deferredWork).toEqual(deferredWork);
    expect(next?.visibleTurnItems).not.toBe(projection.visibleTurnItems);
    expect(next?.visibleTurnItems[0]).not.toBe(firstRow);
    expect(next?.visibleTurnItems[0]?.item).toEqual({ ...updated, deferredWork });
    expect(next?.visibleTurnItems[1]).toBe(secondRow);
  });

  it("inserts live turn items by authoritative ordinal", () => {
    const queuedFuture = commandItem("item-queued-future", "queued", 300);
    const activeAssistant = commandItem("item-active-assistant", "done", 201);
    const queuedRow = {
      position: 0,
      visibility: "local" as const,
      sourceThreadId: threadId,
      sourceItemId: queuedFuture.id,
      item: queuedFuture,
    };
    const projection = {
      ...emptyProjection,
      runs: [run],
      turnItems: [queuedFuture],
      visibleTurnItems: [queuedRow],
    };
    const event = {
      id: "event-active-assistant",
      type: "turn-item.updated",
      threadId,
      runId,
      occurredAt: now,
      payload: activeAssistant,
    } as OrchestrationV2DomainEvent;

    const next = applyOrchestrationV2ProjectionEvent(projection, event);
    expect(next?.visibleTurnItems.map((row) => row.item.id)).toEqual([
      activeAssistant.id,
      queuedFuture.id,
    ]);
    expect(next?.visibleTurnItems.map((row) => row.position)).toEqual([0, 1]);
  });

  it("moves an updated item to its new ordinal and renumbers the rows it passes", () => {
    const inherited = {
      ...commandItem("item-inherited", "parent", 0),
      threadId: ThreadId.make("parent"),
    };
    const items = [
      commandItem("item-a", "a", 1),
      commandItem("item-b", "b", 2),
      commandItem("item-c", "c", 2),
    ];
    const rows = [
      {
        position: 0,
        visibility: "inherited" as const,
        sourceThreadId: inherited.threadId,
        sourceItemId: inherited.id,
        item: inherited,
      },
      ...items.map((item, index) => ({
        position: index + 1,
        visibility: "local" as const,
        sourceThreadId: threadId,
        sourceItemId: item.id,
        item,
      })),
    ];
    const moved = commandItem("item-a", "moved", 2);
    const next = applyOrchestrationV2ProjectionEvent(
      { ...emptyProjection, runs: [run], turnItems: items, visibleTurnItems: rows },
      {
        id: "event-move",
        type: "turn-item.updated",
        threadId,
        runId,
        occurredAt: now,
        payload: moved,
      } as OrchestrationV2DomainEvent,
    );

    // Equal ordinals order by id, so item-a stays ahead of item-b.
    expect(next?.visibleTurnItems.map((row) => [row.item.id, row.position])).toEqual([
      ["item-inherited", 0],
      ["item-a", 1],
      ["item-b", 2],
      ["item-c", 3],
    ]);
    expect(next?.visibleTurnItems[0]).toBe(rows[0]);
    expect(next?.visibleTurnItems[1]?.item).toBe(moved);
    expect(next?.turnItems.map((item) => item.id)).toEqual(["item-a", "item-b", "item-c"]);

    const later = commandItem("item-a", "later", 3);
    const last = applyOrchestrationV2ProjectionEvent(next, {
      id: "event-move-later",
      type: "turn-item.updated",
      threadId,
      runId,
      occurredAt: now,
      payload: later,
    } as OrchestrationV2DomainEvent);
    expect(last?.visibleTurnItems.map((row) => [row.item.id, row.position])).toEqual([
      ["item-inherited", 0],
      ["item-b", 1],
      ["item-c", 2],
      ["item-a", 3],
    ]);
    expect(last?.turnItems.at(0)).toBe(later);
  });

  describe("partial timeline", () => {
    const queuedRunId = RunId.make("run-queued");
    const steerRunId = RunId.make("run-steer");
    const queuedRun = { ...run, id: queuedRunId, ordinal: 2, status: "queued" } as const;
    const steerRun = { ...run, id: steerRunId, ordinal: 3, status: "completed" } as const;
    const runItem = (id: string, itemRunId: RunId, ordinal: number) => ({
      ...commandItem(id, id, ordinal),
      runId: itemRunId,
    });
    const windowOf = (
      runs: ReadonlyArray<OrchestrationV2Run>,
      items: ReadonlyArray<OrchestrationV2TurnItem>,
    ): OrchestrationV2ThreadProjection => ({
      ...emptyProjection,
      runs,
      turnItems: items,
      visibleTurnItems: items.map((item, position) => ({
        position,
        visibility: "local" as const,
        sourceThreadId: threadId,
        sourceItemId: item.id,
        item,
      })),
    });
    const itemEvent = (payload: OrchestrationV2TurnItem) =>
      ({
        id: `event-${payload.id}`,
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload,
      }) as OrchestrationV2DomainEvent;
    const runEvent = (payload: OrchestrationV2Run) =>
      ({
        id: `event-${payload.id}-${payload.status}`,
        type: "run.updated",
        threadId,
        occurredAt: now,
        payload,
      }) as OrchestrationV2DomainEvent;

    it("shows a queued run that starts after a newer steer raised the watermark", () => {
      const steerItems = [
        runItem("item-steer-user", steerRunId, 3_000_001),
        runItem("item-steer-reply", steerRunId, 3_000_002),
      ];
      let projection: OrchestrationV2ThreadProjection | null = windowOf(
        [run, queuedRun, steerRun],
        steerItems,
      );
      let latestLocalTurnOrdinal = 3_000_002;
      const queuedUser = runItem("item-queued-user", queuedRunId, 2_000_001);
      const queuedReply = runItem("item-queued-reply", queuedRunId, 2_000_002);
      for (const event of [
        itemEvent(queuedUser),
        runEvent({ ...queuedRun, status: "running" }),
        itemEvent(queuedReply),
        runEvent({ ...queuedRun, status: "completed" }),
      ]) {
        projection = applyOrchestrationV2ProjectionEvent(projection, event, {
          partialTimeline: true,
          latestLocalTurnOrdinal,
        });
        if (event.type === "turn-item.updated") {
          latestLocalTurnOrdinal = Math.max(latestLocalTurnOrdinal, event.payload.ordinal);
        }
      }

      expect(projection?.visibleTurnItems.map((row) => row.item.id)).toEqual([
        queuedUser.id,
        queuedReply.id,
        ...steerItems.map((item) => item.id),
      ]);
      expect(projection?.turnItems.map((item) => item.id)).toContain(queuedReply.id);
    });

    it("keeps a running run's item when the window starts after its earlier items", () => {
      const runningRun = { ...queuedRun, status: "running" } as const;
      const steerItems = [
        runItem("item-steer-user", steerRunId, 3_000_001),
        runItem("item-steer-reply", steerRunId, 3_000_002),
      ];
      const projection = windowOf([run, runningRun, steerRun], steerItems);
      const reply = runItem("item-running-reply", queuedRunId, 2_000_003);

      const next = applyOrchestrationV2ProjectionEvent(projection, itemEvent(reply), {
        partialTimeline: true,
        latestLocalTurnOrdinal: 3_000_002,
      });

      expect(next?.visibleTurnItems.map((row) => row.item.id)).toEqual([
        reply.id,
        ...steerItems.map((item) => item.id),
      ]);
    });

    it.each([
      { name: "keeps an item of a run already in the window", itemRunId: steerRunId, kept: true },
      { name: "drops an item of a finished run outside the window", itemRunId: runId, kept: false },
    ])("$name that arrives below the watermark", ({ itemRunId, kept }) => {
      const first = runItem("item-first", steerRunId, 3_000_001);
      const later = runItem("item-later", steerRunId, 3_000_003);
      const late = runItem("item-late", itemRunId, 3_000_002);
      const projection = windowOf([run, steerRun], [first, later]);

      const next = applyOrchestrationV2ProjectionEvent(projection, itemEvent(late), {
        partialTimeline: true,
        latestLocalTurnOrdinal: later.ordinal,
      });
      if (kept) {
        expect(next?.visibleTurnItems.map((row) => row.item.id)).toEqual([
          first.id,
          late.id,
          later.id,
        ]);
      } else {
        expect(next).toBe(projection);
      }
    });
  });

  it("hides a steer that fell back to the queue until its run starts", () => {
    const queuedRunId = RunId.make("run-requeued-steer");
    const queuedRun = { ...run, id: queuedRunId, ordinal: 2, status: "queued" } as const;
    const reply = commandItem("item-reply", "reply", 102);
    const steer: OrchestrationV2TurnItem = {
      id: TurnItemId.make("item-steer"),
      threadId,
      runId,
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 101,
      status: "completed",
      title: null,
      startedAt: now,
      completedAt: now,
      updatedAt: now,
      type: "user_message",
      messageId: MessageId.make("message-steer"),
      inputIntent: "steer",
      text: "steer",
      attachments: [],
      createdBy: "user",
      creationSource: "web",
    };
    const event = (type: "run.updated" | "turn-item.updated", payload: unknown) =>
      ({
        id: `event-${type}`,
        type,
        threadId,
        occurredAt: now,
        payload,
      }) as OrchestrationV2DomainEvent;
    const apply = (
      projection: OrchestrationV2ThreadProjection | null,
      events: ReadonlyArray<OrchestrationV2DomainEvent>,
      options?: Parameters<typeof applyOrchestrationV2ProjectionEvent>[2],
    ) =>
      events.reduce(
        (next, item) => applyOrchestrationV2ProjectionEvent(next, item, options),
        projection,
      );
    const visibleIds = (projection: OrchestrationV2ThreadProjection | null) =>
      projection?.visibleTurnItems.map((row) => row.item.id);

    const accepted = apply(emptyProjection, [
      event("run.updated", { ...run, status: "running" }),
      event("turn-item.updated", steer),
      event("turn-item.updated", reply),
    ]);
    expect(visibleIds(accepted)).toEqual([steer.id, reply.id]);

    const queuedSteer = event("turn-item.updated", {
      ...steer,
      runId: queuedRunId,
      inputIntent: "queued_turn",
      status: "pending",
      startedAt: null,
      completedAt: null,
    });
    const requeued = apply(accepted, [event("run.updated", queuedRun), queuedSteer]);
    expect(visibleIds(requeued)).toEqual([reply.id]);

    // Servers publish the start's user item and run update in either order.
    const starting = event("run.updated", { ...queuedRun, status: "starting" });
    const dispatchedSteer = event("turn-item.updated", {
      ...steer,
      runId: queuedRunId,
      inputIntent: "queued_turn",
    });
    expect(visibleIds(apply(requeued, [dispatchedSteer, starting]))).toEqual([steer.id, reply.id]);
    expect(visibleIds(apply(requeued, [starting, dispatchedSteer]))).toEqual([steer.id, reply.id]);
    const cancelled = event("run.updated", { ...queuedRun, status: "cancelled" });
    expect(visibleIds(apply(requeued, [cancelled]))).toEqual([reply.id]);

    // A bounded snapshot taken while queued omits the hidden item, and the
    // newer reply puts it below the watermark.
    const bounded = {
      ...requeued!,
      turnItems: requeued!.turnItems.filter((item) => item.id !== steer.id),
    };
    const partial = { partialTimeline: true, latestLocalTurnOrdinal: reply.ordinal };
    const failed = event("run.updated", { ...queuedRun, status: "failed" });
    const failedSteer = event("turn-item.updated", {
      ...steer,
      runId: queuedRunId,
      inputIntent: "queued_turn",
      status: "failed",
      startedAt: null,
    });
    const retained = apply(bounded, [failedSteer], partial);
    expect(visibleIds(retained)).toEqual([reply.id]);
    expect(visibleIds(apply(retained, [failed], partial))).toEqual([steer.id, reply.id]);
    // Leaving the queue never invents an item the client did not receive.
    expect(visibleIds(apply(bounded, [failed], partial))).toEqual([reply.id]);
  });

  it("removes only hidden local items while preserving inherited rows", () => {
    const inherited = commandItem("item-inherited");
    const local = commandItem("item-local");
    const inheritedRow = {
      position: 0,
      visibility: "inherited" as const,
      sourceThreadId: ThreadId.make("thread-source"),
      sourceItemId: inherited.id,
      item: inherited,
    };
    const localRow = {
      position: 1,
      visibility: "local" as const,
      sourceThreadId: threadId,
      sourceItemId: local.id,
      item: local,
    };
    const projection = {
      ...emptyProjection,
      runs: [run],
      turnItems: [local],
      visibleTurnItems: [inheritedRow, localRow],
    };
    const event = {
      id: "event-run-rollback",
      type: "run.updated",
      threadId,
      runId,
      occurredAt: now,
      payload: { ...run, status: "rolled_back" },
    } as OrchestrationV2DomainEvent;

    const next = applyOrchestrationV2ProjectionEvent(projection, event);
    expect(next?.visibleTurnItems).toEqual([inheritedRow]);
    expect(next?.visibleTurnItems[0]).toBe(inheritedRow);
  });
});

it("does not scan every row against every run for a streaming item update", () => {
  let runReads = 0;
  const runs = Array.from({ length: 100 }, (_, index) => ({
    ...run,
    get id() {
      runReads++;
      return RunId.make(`run-${index}`);
    },
  }));
  const items = Array.from({ length: 1000 }, (_, index) =>
    commandItem(`item-${index}`, "before", index),
  );
  const projection = {
    ...emptyProjection,
    runs,
    turnItems: items,
    visibleTurnItems: items.map((item, position) => ({
      item,
      position,
      visibility: "local" as const,
      sourceThreadId: threadId,
      sourceItemId: item.id,
    })),
  };
  const payload = commandItem("item-999", "after", 999);
  const next = applyOrchestrationV2ProjectionEvent(projection, {
    id: "stream-update",
    type: "turn-item.updated",
    threadId,
    occurredAt: now,
    payload,
  } as OrchestrationV2DomainEvent);
  expect(next?.visibleTurnItems.at(-1)?.item).toBe(payload);
  expect(next?.visibleTurnItems[0]).toBe(projection.visibleTurnItems[0]);
  expect(runReads).toBeLessThanOrEqual(100);
});

it("does not scan ordering or positions for a streamed replacement", () => {
  const size = 100;
  let ordinalReads = 0;
  let positionReads = 0;
  const items = Array.from({ length: size }, (_, index) => ({
    ...commandItem(`item-${index}`, "before", index),
    get ordinal() {
      ordinalReads++;
      return index;
    },
  }));
  const rows = items.map((item, index) => ({
    item,
    get position() {
      positionReads++;
      return index;
    },
    visibility: "local" as const,
    sourceThreadId: threadId,
    sourceItemId: item.id,
  }));
  const payload = commandItem(`item-${size - 1}`, "after", size - 1);
  const next = applyOrchestrationV2ProjectionEvent(
    { ...emptyProjection, runs: [run], turnItems: items, visibleTurnItems: rows },
    {
      id: "stable-replacement",
      type: "turn-item.updated",
      threadId,
      occurredAt: now,
      payload,
    } as OrchestrationV2DomainEvent,
  );

  expect(ordinalReads).toBeLessThanOrEqual(2);
  expect(positionReads).toBeLessThanOrEqual(2);
  expect(next?.visibleTurnItems.at(-1)).toMatchObject({ item: payload, position: size - 1 });
  expect(next?.visibleTurnItems[0]).toBe(rows[0]);
  expect(items.at(-1)).toMatchObject({ output: "before" });
  expect(rows.at(-1)?.item).toBe(items.at(-1));
});

it("rechecks visibility when an existing item changes runs without changing ordinal", () => {
  const first = commandItem("item-first", "first", 1);
  const second = commandItem("item-second", "second", 2);
  const rolledBackRun = { ...run, id: RunId.make("rolled-back"), status: "rolled_back" as const };
  const projection = {
    ...emptyProjection,
    runs: [run, rolledBackRun],
    turnItems: [first, second],
    visibleTurnItems: [first, second].map((item, position) => ({
      item,
      position,
      visibility: "local" as const,
      sourceThreadId: threadId,
      sourceItemId: item.id,
    })),
  };
  const update = (payload: OrchestrationV2TurnItem) =>
    ({
      id: "visibility-update",
      type: "turn-item.updated",
      threadId,
      occurredAt: now,
      payload,
    }) as OrchestrationV2DomainEvent;
  const hidden = applyOrchestrationV2ProjectionEvent(
    projection,
    update({
      ...first,
      runId: rolledBackRun.id,
    }),
  );
  expect(hidden?.visibleTurnItems.map((row) => [row.item.id, row.position])).toEqual([
    [second.id, 0],
  ]);
  const restored = applyOrchestrationV2ProjectionEvent(hidden, update(first));
  expect(restored?.visibleTurnItems.map((row) => [row.item.id, row.position])).toEqual([
    [first.id, 0],
    [second.id, 1],
  ]);
  expect(projection.visibleTurnItems[0]?.item).toBe(first);
});

it("restores deduped bodies from the records it already holds, also in a partial timeline", () => {
  const messageId = MessageId.make("message-deduped");
  const subagentId = NodeId.make("node-deduped");
  const reply = {
    ...commandItem("item-reply", "", 400),
    type: "assistant_message",
    messageId,
    text: "the full reply",
    streaming: false,
  } as unknown as OrchestrationV2TurnItem;
  const subagent = {
    id: subagentId,
    threadId,
    runId,
    parentNodeId: NodeId.make("node-root"),
    origin: "app_owned",
    createdBy: "agent",
    driver: "codex",
    providerInstanceId: ProviderInstanceId.make("codex"),
    providerThreadId: null,
    childThreadId: null,
    nativeTaskRef: null,
    prompt: "the task brief",
    title: null,
    model: null,
    status: "running",
    result: null,
    startedAt: now,
    completedAt: null,
    updatedAt: now,
  } as OrchestrationV2ThreadProjection["subagents"][number];
  const projection = {
    ...emptyProjection,
    runs: [run],
    messages: [
      {
        id: messageId,
        threadId,
        runId,
        nodeId: null,
        role: "assistant",
        text: "the full reply",
        attachments: [],
        streaming: false,
        createdBy: "agent",
        creationSource: "provider",
        createdAt: now,
        updatedAt: now,
      },
    ],
    subagents: [subagent],
  } as OrchestrationV2ThreadProjection;
  const event = (type: string, payload: unknown) =>
    ({
      id: `event-${type}`,
      type,
      threadId,
      runId,
      occurredAt: now,
      payload,
    }) as OrchestrationV2DomainEvent;

  for (const options of [undefined, { partialTimeline: true, latestLocalTurnOrdinal: 300 }]) {
    const withReply = applyOrchestrationV2ProjectionEvent(
      projection,
      event("turn-item.updated", { ...reply, text: "", textOmitted: true }),
      options,
    );
    expect(withReply?.turnItems).toEqual([reply]);
    expect(withReply?.visibleTurnItems.map((row) => row.item)).toEqual([reply]);
  }
  const progressed = applyOrchestrationV2ProjectionEvent(
    projection,
    event("subagent.updated", { ...subagent, prompt: "", promptOmitted: true, progress: "step 2" }),
  );
  expect(progressed?.subagents).toEqual([{ ...subagent, progress: "step 2" }]);
});

describe("provider-thread.updated", () => {
  const providerThread = (
    id: string,
    overrides: Partial<OrchestrationV2ProviderThread> = {},
  ): OrchestrationV2ProviderThread =>
    ({
      id: ProviderThreadId.make(id),
      driver: "codex",
      providerInstanceId: ProviderInstanceId.make("codex"),
      providerSessionId: null,
      appThreadId: threadId,
      ownerNodeId: null,
      nativeThreadRef: null,
      nativeConversationHeadRef: null,
      status: "active",
      firstRunOrdinal: 1,
      lastRunOrdinal: 1,
      handoffIds: [],
      forkedFrom: null,
      createdAt: now,
      updatedAt: now,
      ...overrides,
    }) as OrchestrationV2ProviderThread;
  const apply = (payload: unknown) =>
    applyOrchestrationV2ProjectionEvent(emptyProjection, {
      id: "event-provider-thread",
      type: "provider-thread.updated",
      threadId,
      occurredAt: now,
      payload,
    } as OrchestrationV2DomainEvent);

  it("moves the thread's active provider thread to the new one", () => {
    // The shell already knows the old thread, as it would after a provider switch.
    const projection = applyOrchestrationV2ProjectionEvent(emptyProjection, {
      id: "event-previous-thread",
      type: "provider-thread.updated",
      threadId,
      occurredAt: now,
      payload: providerThread("provider-thread-previous"),
    } as OrchestrationV2DomainEvent);
    expect(projection?.thread.activeProviderThreadId).toBe(
      ProviderThreadId.make("provider-thread-previous"),
    );

    const next = applyOrchestrationV2ProjectionEvent(projection, {
      id: "event-next-thread",
      type: "provider-thread.updated",
      threadId,
      occurredAt: now,
      payload: providerThread("provider-thread-next"),
    } as OrchestrationV2DomainEvent);
    expect(next?.thread.activeProviderThreadId).toBe(ProviderThreadId.make("provider-thread-next"));
  });

  it("retains context on roster updates, but a compaction invalidates it until a new report", () => {
    const update = (id: string, overrides: Partial<OrchestrationV2ProviderThread>) => ({
      id: EventId.make(id),
      type: "provider-thread.updated" as const,
      threadId,
      occurredAt: now,
      payload: providerThread("same", overrides),
    });
    const first = applyOrchestrationV2ProjectionEvents(emptyProjection, [
      update("report", { contextUsage: { usedTokens: 100, maxTokens: 1024 } }),
      update("empty-report", { contextUsage: { usedTokens: 0 } }),
      update("roster", { contextUsage: null }),
    ]);
    expect(first?.providerThreads[0]?.contextUsage).toMatchObject({
      usedTokens: 100,
      maxTokens: 1024,
    });
    const compacted = applyOrchestrationV2ProjectionEvents(first, [
      update("compact", { contextUsage: null, postCompactionPending: true }),
      update("after-compact", { contextUsage: null }),
    ]);
    expect(compacted?.providerThreads[0]).toMatchObject({
      contextUsage: null,
      postCompactionPending: true,
    });
    const refreshed = applyOrchestrationV2ProjectionEvent(
      compacted,
      update("fresh", {
        postCompactionPending: true,
        contextUsage: { usedTokens: 10 },
      }),
    );
    expect(refreshed?.providerThreads[0]?.contextUsage?.usedTokens).toBe(10);
    expect(refreshed?.providerThreads[0]).not.toHaveProperty("postCompactionPending");
    const switched = applyOrchestrationV2ProjectionEvent(
      refreshed,
      update("switch", {
        providerInstanceId: ProviderInstanceId.make("other"),
        contextUsage: null,
      }),
    );
    expect(switched?.providerThreads[0]?.contextUsage).toBeNull();
  });

  it("keeps measured contextUsage across estimates and sparse zeros except after compaction", () => {
    const olderRunId = RunId.make("run-older");
    const update = (
      id: string,
      overrides: Partial<OrchestrationV2ProviderThread>,
      eventRunId?: RunId,
    ) => ({
      id: EventId.make(id),
      type: "provider-thread.updated" as const,
      threadId,
      ...(eventRunId === undefined ? {} : { runId: eventRunId }),
      occurredAt: now,
      payload: providerThread("same", overrides),
    });
    const compactionEvent = (id: string, itemRunId: RunId) =>
      ({
        id: EventId.make(id),
        type: "turn-item.updated" as const,
        threadId,
        runId: itemRunId,
        occurredAt: now,
        payload: {
          id: TurnItemId.make(`compact-${id}`),
          threadId,
          runId: itemRunId,
          nodeId: NodeId.make("node-compact"),
          providerThreadId: null,
          providerTurnId: null,
          nativeItemRef: null,
          parentItemId: null,
          ordinal: 1,
          status: "completed" as const,
          title: "Compact",
          startedAt: now,
          completedAt: now,
          updatedAt: now,
          type: "compaction" as const,
          driver: "codex" as const,
        },
      }) as OrchestrationV2DomainEvent;

    const measured = applyOrchestrationV2ProjectionEvents(emptyProjection, [
      update(
        "measured",
        {
          contextUsage: {
            usedTokens: 1_200,
            ttftMs: 10,
            outputDurationMs: 400,
            maxTokens: 8_192,
            inputTokens: 1_000,
            cachedInputTokens: 90,
            autoCompactThreshold: 6_000,
            autoCompactThresholdSource: "config",
            compactsAutomatically: true,
          },
        },
        runId,
      ),
      update("sparse-zero", { contextUsage: { usedTokens: 0, inputTokens: 0 } }, runId),
      compactionEvent("older", olderRunId),
      update(
        "estimate-rejected",
        { contextUsage: { usedTokens: 99, inputTokens: 90, maxTokens: 16_384, estimated: true } },
        runId,
      ),
    ]);
    expect(measured?.providerThreads[0]?.contextUsage).toEqual({
      usedTokens: 1_200,
      maxTokens: 16_384,
      inputTokens: 1_000,
      cachedInputTokens: 90,
      autoCompactThreshold: 6_000,
      autoCompactThresholdSource: "config",
      compactsAutomatically: true,
    });

    const priorTiming = applyOrchestrationV2ProjectionEvent(
      measured,
      update("timed", { contextUsage: { usedTokens: 1_300, ttftMs: 0, outputDurationMs: 500 } }),
    );
    const roster = applyOrchestrationV2ProjectionEvent(
      priorTiming,
      update("roster", { contextUsage: null }),
    );
    expect(roster?.providerThreads[0]?.contextUsage).toMatchObject({
      ttftMs: 0,
      outputDurationMs: 500,
    });
    const estimated = applyOrchestrationV2ProjectionEvent(
      roster,
      update("next", { contextUsage: { usedTokens: 1_400, estimated: true } }),
    );
    expect(estimated?.providerThreads[0]?.contextUsage).not.toHaveProperty("ttftMs");
    expect(estimated?.providerThreads[0]?.contextUsage).not.toHaveProperty("outputDurationMs");

    const fresh = applyOrchestrationV2ProjectionEvent(
      roster,
      update("fresh", {
        contextUsage: { usedTokens: 100, model: "m", outputDurationMs: 800 },
      }),
    );
    expect(fresh?.providerThreads[0]?.contextUsage).toEqual({
      usedTokens: 100,
      model: "m",
      outputDurationMs: 800,
      maxTokens: 16_384,
      autoCompactThreshold: 6_000,
      autoCompactThresholdSource: "config",
      compactsAutomatically: true,
    });

    const postCompactionEstimate = applyOrchestrationV2ProjectionEvents(measured, [
      compactionEvent("current", runId),
      update(
        "estimate-after-compact",
        { contextUsage: { usedTokens: 15, estimated: true } },
        runId,
      ),
    ]);
    expect(postCompactionEstimate?.providerThreads[0]?.contextUsage).toEqual({
      usedTokens: 15,
      estimated: true,
      maxTokens: 16_384,
      autoCompactThreshold: 6_000,
      autoCompactThresholdSource: "config",
      compactsAutomatically: true,
    });

    const postCompactionZero = applyOrchestrationV2ProjectionEvent(
      postCompactionEstimate,
      update("zero-after-compact", {
        postCompactionPending: true,
        contextUsage: { usedTokens: 0 },
      }),
    );
    expect(postCompactionZero?.providerThreads[0]?.contextUsage).toEqual({
      usedTokens: 0,
      maxTokens: 16_384,
      autoCompactThreshold: 6_000,
      autoCompactThresholdSource: "config",
      compactsAutomatically: true,
    });
    expect(postCompactionZero?.providerThreads[0]).not.toHaveProperty("postCompactionPending");
  });

  it("keeps the active provider thread for queued placeholders and other threads", () => {
    const queued = apply(
      providerThread("provider-thread-queued", {
        status: "not_loaded",
        firstRunOrdinal: null,
        providerSessionId: null,
      }),
    );
    expect(queued?.thread.activeProviderThreadId).toBeNull();

    const foreign = apply(
      providerThread("provider-thread-foreign", { appThreadId: ThreadId.make("other-thread") }),
    );
    expect(foreign?.thread.activeProviderThreadId).toBeNull();
    expect(foreign?.providerThreads.map((thread) => thread.id)).toEqual([
      ProviderThreadId.make("provider-thread-foreign"),
    ]);
  });
});

describe("visibility guards and batched projection events", () => {
  it("skips visibleTurnItems scans on steady-state run and attempt updates but recomputes on visibility transitions", () => {
    let visibilityReads = 0;
    const baseItems = Array.from({ length: 50 }, (_, index) =>
      commandItem(`steady-item-${index}`, "ok", index),
    );
    const activeRunId = RunId.make("run-steady");
    const activeRun: OrchestrationV2Run = {
      ...run,
      id: activeRunId,
      ordinal: 2,
      status: "starting",
    };
    const activeItem = { ...commandItem("active-item", "ok", 50), runId: activeRunId };
    const rows = [...baseItems, activeItem].map((item, position) => ({
      item,
      position,
      get visibility() {
        visibilityReads += 1;
        return "local" as const;
      },
      sourceThreadId: threadId,
      sourceItemId: item.id,
    }));
    const startProjection: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs: [run, activeRun],
      turnItems: [...baseItems, activeItem],
      visibleTurnItems: rows,
    };

    const running = applyOrchestrationV2ProjectionEvent(startProjection, {
      id: "ev-run-running",
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: { ...activeRun, status: "running" },
    } as OrchestrationV2DomainEvent);
    const completed = applyOrchestrationV2ProjectionEvent(running, {
      id: "ev-run-completed",
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: { ...activeRun, status: "completed" },
    } as OrchestrationV2DomainEvent);
    const attemptCompleted = applyOrchestrationV2ProjectionEvent(completed, {
      id: "ev-attempt-completed",
      type: "run-attempt.updated",
      threadId,
      occurredAt: now,
      payload: {
        id: "attempt-steady" as never,
        runId: activeRunId,
        attemptOrdinal: 1,
        rootNodeId: NodeId.make("node-steady"),
        providerInstanceId: ProviderInstanceId.make("codex"),
        providerThreadId: null,
        providerTurnId: null,
        reason: "initial",
        status: "completed",
        startedAt: now,
        completedAt: now,
      },
    } as unknown as OrchestrationV2DomainEvent);
    expect(visibilityReads).toBe(0);
    expect(attemptCompleted?.visibleTurnItems).toBe(rows);

    const rolledBack = applyOrchestrationV2ProjectionEvent(attemptCompleted, {
      id: "ev-run-rolled-back",
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: { ...activeRun, status: "rolled_back" },
    } as OrchestrationV2DomainEvent);
    expect(visibilityReads).toBeGreaterThan(0);
    expect(rolledBack?.visibleTurnItems.some((entry) => entry.sourceItemId === activeItem.id)).toBe(
      false,
    );
  });

  it("handles queued->starting restore and running->superseded hiding", () => {
    const queuedRunId = RunId.make("run-queued-transition");
    const queuedRun: OrchestrationV2Run = { ...run, id: queuedRunId, ordinal: 2, status: "queued" };
    const queuedUserItem = {
      id: TurnItemId.make("item-queued-user"),
      threadId,
      runId: queuedRunId,
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 10,
      status: "completed" as const,
      title: null,
      startedAt: now,
      completedAt: now,
      updatedAt: now,
      type: "user_message" as const,
      messageId: MessageId.make("msg-queued-user"),
      text: "Queued prompt",
      attachments: [],
      inputIntent: "queued_turn" as const,
    } as unknown as OrchestrationV2TurnItem;
    const interruptNodeId = NodeId.make("node-superseded");
    const interruptResult = {
      id: TurnItemId.make("item-interrupt-result"),
      threadId,
      runId,
      nodeId: interruptNodeId,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 5,
      status: "completed" as const,
      title: null,
      startedAt: now,
      completedAt: now,
      updatedAt: now,
      type: "run_interrupt_result" as const,
      outcome: "interrupted" as const,
      summary: "Interrupted",
    } as unknown as OrchestrationV2TurnItem;
    const initial: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs: [run, queuedRun],
      turnItems: [interruptResult, queuedUserItem],
      visibleTurnItems: [
        {
          item: interruptResult,
          position: 0,
          visibility: "local",
          sourceThreadId: threadId,
          sourceItemId: interruptResult.id,
        },
      ],
    };
    const started = applyOrchestrationV2ProjectionEvent(initial, {
      id: "ev-queued-to-starting",
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: { ...queuedRun, status: "starting" },
    } as OrchestrationV2DomainEvent);
    expect(started?.visibleTurnItems.map((entry) => entry.sourceItemId)).toEqual([
      interruptResult.id,
      queuedUserItem.id,
    ]);

    const superseded = applyOrchestrationV2ProjectionEvent(started, {
      id: "ev-attempt-superseded",
      type: "run-attempt.updated",
      threadId,
      occurredAt: now,
      payload: {
        id: "attempt-1" as never,
        runId,
        attemptOrdinal: 1,
        rootNodeId: interruptNodeId,
        providerInstanceId: ProviderInstanceId.make("codex"),
        providerThreadId: null,
        providerTurnId: null,
        reason: "initial",
        status: "superseded",
        startedAt: now,
        completedAt: now,
      },
    } as unknown as OrchestrationV2DomainEvent);
    expect(superseded?.visibleTurnItems.map((entry) => entry.sourceItemId)).toEqual([
      queuedUserItem.id,
    ]);
  });

  it("hits the tail run in O(1) when checking streaming item visibility", () => {
    let runReads = 0;
    const runs = Array.from({ length: 100 }, (_, index) => ({
      ...run,
      get id() {
        runReads += 1;
        return RunId.make(`run-tail-${index}`);
      },
    }));
    const tailRunId = RunId.make("run-tail-99");
    const tailItem = { ...commandItem("tail-item", "before", 1), runId: tailRunId };
    const initial: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs,
      turnItems: [tailItem],
      visibleTurnItems: [
        {
          item: tailItem,
          position: 0,
          visibility: "local",
          sourceThreadId: threadId,
          sourceItemId: tailItem.id,
        },
      ],
    };
    const next = applyOrchestrationV2ProjectionEvent(initial, {
      id: "ev-tail-item",
      type: "turn-item.updated",
      threadId,
      occurredAt: now,
      payload: { ...tailItem, output: "after" },
    } as OrchestrationV2DomainEvent);
    expect(next?.visibleTurnItems[0]?.item).toMatchObject({ output: "after" });
    expect(runReads).toBe(1);
  });

  it.each([false, true])(
    "reads linearly many IDs for batch appends (partial %s)",
    (partialTimeline) => {
      const initial = { ...emptyProjection, runs: [run] };
      const measure = (size: number) => {
        let reads = 0;
        const events = Array.from({ length: size }, (_, ordinal) => {
          const item = commandItem(`append-${ordinal}`, "done", ordinal);
          return {
            id: EventId.make(`ev-append-${ordinal}`),
            type: "turn-item.updated" as const,
            threadId,
            occurredAt: now,
            payload: {
              ...item,
              get id() {
                reads++;
                return item.id;
              },
            },
          };
        });
        const batched = applyOrchestrationV2ProjectionEvents(initial, events, { partialTimeline });
        const batchReads = reads;
        const sequential = events.reduce<OrchestrationV2ThreadProjection | null>(
          (acc, event, index) =>
            applyOrchestrationV2ProjectionEvent(acc, event, {
              partialTimeline,
              latestLocalTurnOrdinal: index === 0 ? null : index - 1,
            }),
          initial,
        );
        expect(batched).toEqual(sequential);
        expect(batched?.turnItems.map((item) => item.id)).toEqual(events.map((e) => e.payload.id));
        expect(batched?.visibleTurnItems.map((row) => [row.sourceItemId, row.position])).toEqual(
          events.map((event, index) => [event.payload.id, index]),
        );
        return batchReads;
      };
      const small = measure(128);
      const large = measure(256);
      expect(small).toBeGreaterThan(0);
      expect(large, `ID reads: 128 -> ${small}, 256 -> ${large}`).toBeLessThanOrEqual(small * 2.2);
    },
  );

  it("keeps batch lookups correct after reordering, hiding and filtering rows", () => {
    const other = { ...run, id: RunId.make("other-run") };
    const initial = { ...emptyProjection, runs: [run, other] };
    const update = (id: string, ordinal: number, owner = runId) => ({
      id: EventId.make(`ev-${id}-${ordinal}-${owner}`),
      type: "turn-item.updated" as const,
      threadId,
      occurredAt: now,
      payload: { ...commandItem(id, "done", ordinal), runId: owner },
    });
    const events = [
      update("a", 1),
      update("b", 2),
      update("c", 3),
      update("a", 4),
      update("b", 2, other.id),
      {
        id: EventId.make("rollback-other"),
        type: "run.updated" as const,
        threadId,
        occurredAt: now,
        payload: { ...other, status: "rolled_back" as const },
      },
      update("c", 3),
      update("c", 3, other.id),
      update("a", 4),
      update("b", 2),
      update("a", 4),
    ];
    const batched = applyOrchestrationV2ProjectionEvents(initial, events);
    const sequential = events.reduce<OrchestrationV2ThreadProjection | null>(
      (acc, event) => applyOrchestrationV2ProjectionEvent(acc, event),
      initial,
    );
    expect(batched).toEqual(sequential);
    expect(batched?.visibleTurnItems.map((row) => [row.sourceItemId, row.position])).toEqual([
      ["b", 0],
      ["a", 1],
    ]);
  });

  it("handles empty, single-event, and large batches equivalently while preserving replacement hints", () => {
    let itemReads = 0;
    let visibleReads = 0;
    const items = Array.from({ length: 30 }, (_, index) => {
      const item = commandItem(`batch-item-${index}`, "init", index);
      return {
        ...item,
        get id() {
          itemReads++;
          return item.id;
        },
      };
    });
    const initial: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs: [run],
      turnItems: items,
      visibleTurnItems: items.map((item, position) => ({
        item,
        position,
        visibility: "local",
        sourceThreadId: threadId,
        get sourceItemId() {
          visibleReads++;
          return item.id;
        },
      })),
    };
    expect(applyOrchestrationV2ProjectionEvents(initial, [])).toBe(initial);

    const singleEvent = {
      id: "ev-single",
      type: "turn-item.updated",
      threadId,
      occurredAt: now,
      payload: commandItem("batch-item-29", "single-delta", 29),
    } as OrchestrationV2DomainEvent;
    const singleNext = applyOrchestrationV2ProjectionEvents(initial, [singleEvent]);
    expect(itemReads).toBe(2);
    expect(visibleReads).toBe(1);
    expect(
      getProjectionArrayReplacementIndex(initial.visibleTurnItems, singleNext!.visibleTurnItems),
    ).toBe(29);

    const sameIndexEvents = Array.from(
      { length: 40 },
      (_, index) =>
        ({
          id: `ev-delta-${index}`,
          type: "turn-item.updated",
          threadId,
          occurredAt: now,
          payload: commandItem("batch-item-29", `delta-${index}`, 29),
        }) as OrchestrationV2DomainEvent,
    );
    const batchedSameIndex = applyOrchestrationV2ProjectionEvents(initial, sameIndexEvents);
    const sequentialSameIndex = sameIndexEvents.reduce<OrchestrationV2ThreadProjection | null>(
      (acc, event) => applyOrchestrationV2ProjectionEvent(acc, event),
      initial,
    );
    expect(batchedSameIndex).toEqual(sequentialSameIndex);
    expect(
      getProjectionArrayReplacementIndex(
        initial.visibleTurnItems,
        batchedSameIndex!.visibleTurnItems,
      ),
    ).toBe(29);

    const mixedEvents: OrchestrationV2DomainEvent[] = [
      {
        id: "ev-append-1",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: commandItem("batch-item-30", "new-30", 30),
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-stale-drop",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: { ...commandItem("batch-item-stale", "stale", 15), runId: null },
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-append-2",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: commandItem("batch-item-31", "new-31", 31),
      } as OrchestrationV2DomainEvent,
    ];
    let batchWatermark = 29;
    const beforeDroppedBatch = visibleReads;
    expect(
      applyOrchestrationV2ProjectionEvents(initial, [mixedEvents[1]!, mixedEvents[1]!], {
        partialTimeline: true,
        latestLocalTurnOrdinal: batchWatermark,
      }),
    ).toBe(initial);
    expect(visibleReads - beforeDroppedBatch).toBeLessThanOrEqual(
      initial.visibleTurnItems.length + 1,
    );
    const batchedMixed = applyOrchestrationV2ProjectionEvents(initial, mixedEvents, {
      partialTimeline: true,
      latestLocalTurnOrdinal: batchWatermark,
      onLatestLocalTurnOrdinal: (ordinal) => {
        batchWatermark = ordinal;
      },
    });
    let seqWatermark = 29;
    const sequentialMixed = mixedEvents.reduce<OrchestrationV2ThreadProjection | null>(
      (acc, event) => {
        const updated = applyOrchestrationV2ProjectionEvent(acc, event, {
          partialTimeline: true,
          latestLocalTurnOrdinal: seqWatermark,
        });
        if (updated !== acc && event.type === "turn-item.updated") {
          seqWatermark = Math.max(seqWatermark, event.payload.ordinal);
        }
        return updated;
      },
      initial,
    );
    expect(batchedMixed).toEqual(sequentialMixed);
    expect(batchWatermark).toBe(seqWatermark);
    expect(
      batchedMixed?.visibleTurnItems.some(
        (entry) => entry.sourceItemId === TurnItemId.make("batch-item-stale"),
      ),
    ).toBe(false);
    expect(
      getProjectionArrayReplacementIndex(initial.visibleTurnItems, batchedMixed!.visibleTurnItems),
    ).toBeUndefined();
  });

  it("replaces settled estimates across live delivery, replay and late usage", () => {
    const settled = (ordinal: number, cost?: number) => ({
      id: EventId.make(`cost-${ordinal}`),
      type: "provider-turn.updated" as const,
      threadId,
      occurredAt: now,
      payload: {
        id: ProviderTurnId.make(`turn-${ordinal}`),
        providerThreadId: ProviderThreadId.make("cost-thread"),
        nodeId: NodeId.make("cost-node"),
        runAttemptId: null,
        nativeTurnRef: null,
        ordinal,
        status: "completed" as const,
        startedAt: now,
        completedAt: now,
        model: "example",
        tokenUsage: { usedTokens: 100, inputTokens: 80, outputTokens: 20, updatedAt: "2026-06-20" },
        ...(cost === undefined
          ? {}
          : { usageEstimate: { estimatedCostUsd: cost, cacheSavingsUsd: cost / 2 } }),
      },
    });
    const first = applyOrchestrationV2ProjectionEvent(emptyProjection, settled(1, 2));
    expect(first?.telemetry).toMatchObject({
      turnCount: 1,
      estimatedCostUsd: 2,
      cacheSavingsUsd: 1,
    });
    const next = applyOrchestrationV2ProjectionEvents(first, [
      settled(2, 4),
      settled(2, 4),
      settled(1, 6),
    ]);
    expect(next?.telemetry).toMatchObject({
      turnCount: 2,
      estimatedCostUsd: 10,
      cacheSavingsUsd: 5,
    });
    const incomplete = applyOrchestrationV2ProjectionEvent(
      {
        ...emptyProjection,
        telemetry: {
          ...first!.telemetry!,
          estimatedCostUsd: undefined,
          cacheSavingsUsd: undefined,
        },
      },
      settled(2, 4),
    );
    expect(incomplete?.telemetry?.estimatedCostUsd).toBeUndefined();
    expect(incomplete?.telemetry?.partialCost).toEqual({ estimatedCostUsd: 4, cacheSavingsUsd: 2 });
    const paged = applyOrchestrationV2ProjectionEvents(incomplete, [
      settled(2, 6),
      settled(2, 6),
      settled(3),
      settled(3, 2),
    ]);
    expect(paged?.telemetry?.estimatedCostUsd).toBeUndefined();
    expect(paged?.telemetry?.partialCost).toEqual({ estimatedCostUsd: 8, cacheSavingsUsd: 4 });
    const unknown = applyOrchestrationV2ProjectionEvent(next, settled(3));
    expect(unknown?.telemetry?.estimatedCostUsd).toBeUndefined();
    expect(unknown?.telemetry?.cacheSavingsUsd).toBeUndefined();
    expect(unknown?.telemetry?.partialCost).toEqual({ estimatedCostUsd: 10, cacheSavingsUsd: 5 });
    const adjusted = applyOrchestrationV2ProjectionEvents(unknown, [
      settled(1, 4),
      settled(1, 4),
      settled(4, 8),
      settled(3),
    ]);
    expect(adjusted?.telemetry?.estimatedCostUsd).toBeUndefined();
    expect(adjusted?.telemetry?.partialCost).toEqual({ estimatedCostUsd: 16, cacheSavingsUsd: 8 });
    const recovered = applyOrchestrationV2ProjectionEvent(adjusted, settled(3, 2));
    expect(recovered?.telemetry?.partialCost).toBeUndefined();
    expect(recovered?.telemetry).toMatchObject({ estimatedCostUsd: 18, cacheSavingsUsd: 9 });
    const withChild = settled(3, 4);
    const child = applyOrchestrationV2ProjectionEvent(next, {
      ...withChild,
      payload: {
        ...withChild.payload,
        turnTokenUsage: {
          usageScope: "main_agent",
          usageStatus: "complete",
          hasSubagents: true,
          inputTokens: 80,
          outputTokens: 20,
          otherUsage: { inputTokens: 12, outputTokens: 2 },
        },
      },
    });
    expect(child?.telemetry?.estimatedCostUsd).toBeUndefined();
    expect(child?.telemetry?.partialCost).toEqual({ estimatedCostUsd: 14, cacheSavingsUsd: 7 });
    const undoChild = applyOrchestrationV2ProjectionEvent(child, {
      ...withChild,
      payload: { ...withChild.payload, status: "rolled_back" },
    });
    expect(undoChild?.telemetry).toMatchObject({ estimatedCostUsd: 10, cacheSavingsUsd: 5 });
    expect(undoChild?.telemetry?.partialCost).toBeUndefined();
    expect(
      applyOrchestrationV2ProjectionEvent(unknown, settled(3, 2))?.telemetry?.estimatedCostUsd,
    ).toBe(12);
  });

  it("merges independent reports and settles interrupted token usage exactly once", () => {
    const base = {
      id: ProviderTurnId.make("interrupted-turn"),
      nodeId: NodeId.make("node"),
      providerThreadId: ProviderThreadId.make("thread"),
      ordinal: 1,
      nativeTurnRef: null,
      runAttemptId: null,
      startedAt: now,
      completedAt: null,
      status: "running" as const,
    };
    const turnEvent = (
      id: string,
      payload: OrchestrationV2ThreadProjection["providerTurns"][number],
    ) => ({
      id: EventId.make(id),
      type: "provider-turn.updated" as const,
      threadId,
      occurredAt: now,
      payload,
    });
    const partial = {
      usageScope: "main_agent" as const,
      usageStatus: "partial" as const,
      hasSubagents: false,
    };
    const updatedAt = DateTime.formatIso(now);
    const live = applyOrchestrationV2ProjectionEvents(emptyProjection, [
      turnEvent("initial", {
        ...base,
        tokenUsage: {
          usedTokens: 90,
          maxTokens: 1024,
          inputTokens: 90,
          cachedInputTokens: 70,
          estimated: true,
          updatedAt,
        },
        turnTokenUsage: { ...partial, outputTokens: 9 },
      }),
      turnEvent("second", {
        ...base,
        tokenUsage: { usedTokens: 105, updatedAt },
        turnTokenUsage: { ...partial, inputTokens: 96 },
      }),
      turnEvent("empty", { ...base, tokenUsage: { usedTokens: 0, maxTokens: 0, updatedAt } }),
    ]);
    expect(live?.providerTurns[0]?.tokenUsage).toMatchObject({ usedTokens: 105, maxTokens: 1024 });
    expect(live?.providerTurns[0]?.tokenUsage).not.toHaveProperty("estimated");
    expect(live?.providerTurns[0]?.turnTokenUsage).toMatchObject({
      inputTokens: 96,
      outputTokens: 9,
    });
    const stopped = { ...base, status: "interrupted" as const, completedAt: now };
    const settled = applyOrchestrationV2ProjectionEvents(live, [
      turnEvent("stop", stopped),
      turnEvent("duplicate", stopped),
    ]);
    expect(settled?.telemetry).toMatchObject({
      turnCount: 1,
      totalInputTokens: 96,
      totalCachedInputTokens: 70,
      totalOutputTokens: 9,
    });
  });

  it("protects measured turn usage from estimates and sparse zeros while preserving turnTokenUsage details", () => {
    const base = {
      id: ProviderTurnId.make("measured-turn"),
      nodeId: NodeId.make("node-measured"),
      providerThreadId: ProviderThreadId.make("thread-measured"),
      ordinal: 1,
      nativeTurnRef: null,
      runAttemptId: null,
      startedAt: now,
      completedAt: null,
      status: "running" as const,
    };
    const turnEvent = (
      id: string,
      payload: OrchestrationV2ThreadProjection["providerTurns"][number],
      eventRunId?: RunId,
    ) => ({
      id: EventId.make(id),
      type: "provider-turn.updated" as const,
      threadId,
      ...(eventRunId === undefined ? {} : { runId: eventRunId }),
      occurredAt: now,
      payload,
    });
    const partial = {
      usageScope: "main_agent" as const,
      usageStatus: "partial" as const,
      hasSubagents: false,
    };
    const updatedAt = DateTime.formatIso(now);

    const protectedTurn = applyOrchestrationV2ProjectionEvents(emptyProjection, [
      turnEvent(
        "measured",
        {
          ...base,
          tokenUsage: {
            usedTokens: 42,
            inputTokens: 35,
            outputTokens: 7,
            maxTokens: 200,
            autoCompactThreshold: 150,
            updatedAt,
          },
          turnTokenUsage: {
            ...partial,
            inputTokens: 50,
            cachedInputTokens: 20,
            outputDurationMs: 600,
            otherUsage: { inputTokens: 6, outputTokens: 8 },
          },
        },
        runId,
      ),
      turnEvent(
        "estimated-and-sparse",
        {
          ...base,
          tokenUsage: {
            usedTokens: 99,
            inputTokens: 90,
            maxTokens: 250,
            estimated: true,
            updatedAt,
          },
          turnTokenUsage: {
            ...partial,
            inputTokens: 0,
            outputTokens: 12,
            otherUsage: { inputTokens: 0, outputTokens: 10 },
          },
        },
        runId,
      ),
      turnEvent(
        "interrupted-zero",
        {
          ...base,
          status: "interrupted",
          completedAt: now,
          tokenUsage: { usedTokens: 0, maxTokens: null, updatedAt },
        },
        runId,
      ),
    ]);
    expect(protectedTurn?.providerTurns[0]?.tokenUsage).toEqual({
      usedTokens: 42,
      inputTokens: 35,
      outputTokens: 7,
      maxTokens: 250,
      autoCompactThreshold: 150,
      updatedAt,
    });
    expect(protectedTurn?.providerTurns[0]?.turnTokenUsage).toEqual({
      ...partial,
      inputTokens: 50,
      cachedInputTokens: 20,
      outputTokens: 12,
      outputDurationMs: 600,
      otherUsage: { inputTokens: 6, outputTokens: 10 },
    });
    expect(protectedTurn?.telemetry).toMatchObject({
      turnCount: 1,
      totalInputTokens: 50,
      totalCachedInputTokens: 20,
      totalOutputTokens: 12,
      totalOutputDurationMs: 600,
      subagentInputTokens: 0,
      subagentOutputTokens: 0,
      compactionUsage: { inputTokens: 6, outputTokens: 10 },
    });

    const compactedTurn = applyOrchestrationV2ProjectionEvents(protectedTurn, [
      {
        id: EventId.make("turn-compact"),
        type: "turn-item.updated",
        threadId,
        runId,
        occurredAt: now,
        payload: {
          id: TurnItemId.make("turn-compact-item"),
          threadId,
          runId,
          nodeId: base.nodeId,
          providerThreadId: base.providerThreadId,
          providerTurnId: base.id,
          nativeItemRef: null,
          parentItemId: null,
          ordinal: 1,
          status: "running",
          title: "Compact",
          startedAt: now,
          completedAt: null,
          updatedAt: now,
          type: "compaction",
          driver: "codex",
        },
      } as OrchestrationV2DomainEvent,
      turnEvent(
        "post-compact-estimate",
        {
          ...base,
          status: "interrupted",
          completedAt: now,
          tokenUsage: { usedTokens: 9, estimated: true, updatedAt },
        },
        runId,
      ),
    ]);
    expect(compactedTurn?.providerTurns[0]?.tokenUsage).toEqual({
      usedTokens: 9,
      estimated: true,
      maxTokens: 250,
      autoCompactThreshold: 150,
      updatedAt,
    });
    expect(compactedTurn?.providerTurns[0]?.turnTokenUsage).toEqual({
      ...partial,
      inputTokens: 50,
      cachedInputTokens: 20,
      outputTokens: 12,
      outputDurationMs: 600,
      otherUsage: { inputTokens: 6, outputTokens: 10 },
    });

    const reading = {
      usedTokens: 100,
      model: "m",
      outputTokens: 80,
      ttftMs: 10,
      outputDurationMs: 500,
      maxTokens: 1_000,
      updatedAt,
    };
    const before = {
      ...emptyProjection,
      providerTurns: [
        { ...base, tokenUsage: reading, turnTokenUsage: { ...partial, inputTokens: 20 } },
      ],
      turnItems: compactedTurn!.turnItems,
    };
    const terminal = { ...base, status: "completed" as const, completedAt: now };
    const omitted = turnEvent("omitted", terminal, runId);
    expect(
      applyOrchestrationV2ProjectionEvent(before, omitted)?.providerTurns[0]?.tokenUsage,
    ).toEqual(reading);
    const completed = {
      ...before,
      turnItems: before.turnItems.map((item) => ({ ...item, status: "completed" as const })),
    };
    const unrelated = turnEvent("other", terminal, RunId.make("other"));
    expect(
      applyOrchestrationV2ProjectionEvent(completed, unrelated)?.providerTurns[0]?.tokenUsage,
    ).toEqual(reading);
    const cleared = applyOrchestrationV2ProjectionEvent(completed, omitted);
    expect(cleared?.providerTurns[0]?.tokenUsage).toBeUndefined();
    expect(cleared?.telemetry).toMatchObject({
      totalInputTokens: 20,
      totalOutputTokens: 0,
      timedOutputTokens: 0,
      totalOutputDurationMs: 0,
    });
    const refreshed = { usedTokens: 10, model: "m", outputDurationMs: 800, updatedAt };
    const fresh = applyOrchestrationV2ProjectionEvent(
      completed,
      turnEvent("fresh", { ...terminal, tokenUsage: refreshed }, runId),
    );
    expect(fresh?.providerTurns[0]?.tokenUsage).toEqual({
      ...refreshed,
      ttftMs: 10,
      maxTokens: 1_000,
    });
    expect(fresh?.telemetry).toMatchObject({ totalOutputTokens: 0, timedOutputTokens: 0 });

    const compactOnly = applyOrchestrationV2ProjectionEvent(
      emptyProjection,
      turnEvent(
        "manual-compact",
        {
          ...terminal,
          tokenUsage: reading,
          turnTokenUsage: {
            ...partial,
            usageStatus: "unavailable",
            otherUsage: { inputTokens: 20, outputTokens: 80 },
          },
        },
        runId,
      ),
    );
    expect(compactOnly?.telemetry).toMatchObject({
      totalInputTokens: 0,
      totalOutputTokens: 0,
      timedOutputTokens: 0,
      totalOutputDurationMs: 0,
      subagentInputTokens: 0,
      subagentOutputTokens: 0,
    });
  });

  it.each([
    [2, 1_000],
    [20, 249],
    [125, 250],
    [1_600, 1_000],
    [20.5, 1_000],
    [20, 1_000.5],
    [20, Number.MAX_SAFE_INTEGER + 1],
    [20, Number.NaN],
    [Number.POSITIVE_INFINITY, 1_000],
  ])("rejects invalid raw timing %s tokens over %sms before rounding or fallback", (tokens, ms) => {
    const usage = providerTurnTelemetryUsage({
      turnTokenUsage: {
        usageScope: "main_agent",
        usageStatus: "partial",
        hasSubagents: false,
        outputTokens: tokens,
        outputDurationMs: ms,
      },
      tokenUsage: { usedTokens: 100, outputTokens: 100, outputDurationMs: 1_000, updatedAt: "now" },
    });
    expect(usage).toMatchObject({ timedOutputTokens: 0, outputDurationMs: 0 });
  });

  it("replaces timing independently of cost as sparse turns cross the speed limit", () => {
    const event = (
      id: string,
      counters: { outputTokens?: number; outputDurationMs?: number; ttftMs?: number },
    ) => ({
      id: EventId.make(id),
      type: "provider-turn.updated" as const,
      threadId,
      occurredAt: now,
      payload: {
        id: ProviderTurnId.make("late"),
        providerThreadId: ProviderThreadId.make("thread"),
        nodeId: NodeId.make("node"),
        runAttemptId: null,
        nativeTurnRef: null,
        ordinal: 1,
        model: "original",
        startedAt: now,
        completedAt: now,
        status: "completed" as const,
        tokenUsage: { usedTokens: 100, updatedAt: DateTime.formatIso(now), ...counters },
        usageEstimate: { estimatedCostUsd: 2, cacheSavingsUsd: 1 },
      },
    });
    const initial = applyOrchestrationV2ProjectionEvent(
      emptyProjection,
      event("first", { outputTokens: 100, outputDurationMs: 1_000, ttftMs: 0 }),
    );
    const outlier = applyOrchestrationV2ProjectionEvent(
      initial,
      event("short", { outputTokens: 1_600, outputDurationMs: 200, ttftMs: 30 }),
    );
    expect(outlier?.providerTurns[0]?.tokenUsage).toMatchObject({
      outputDurationMs: 1_000,
      ttftMs: 0,
    });
    expect(outlier?.telemetry).toMatchObject({
      ttftSumMs: 0,
      ttftCount: 1,
      totalOutputTokens: 1_600,
      timedOutputTokens: 0,
      totalOutputDurationMs: 0,
      estimatedCostUsd: 2,
    });
    const fixed = event("long", { outputDurationMs: 8_000 });
    const corrected = applyOrchestrationV2ProjectionEvents(outlier, [fixed, fixed]);
    expect(corrected?.telemetry).toMatchObject({
      totalOutputTokens: 1_600,
      timedOutputTokens: 1_600,
      totalOutputDurationMs: 8_000,
      estimatedCostUsd: 2,
    });
    const switched = event("new-model", { outputTokens: 30 });
    const reset = applyOrchestrationV2ProjectionEvent(corrected, {
      ...switched,
      payload: { ...switched.payload, model: "new" },
    });
    expect(reset?.providerTurns[0]?.tokenUsage).not.toHaveProperty("ttftMs");
    expect(reset?.telemetry).toMatchObject({
      ttftSumMs: 0,
      ttftCount: 0,
      totalOutputTokens: 30,
      timedOutputTokens: 0,
      totalOutputDurationMs: 0,
    });
  });

  it("absorbs completed provider-turn and turn-item telemetry incrementally", () => {
    const providerTurnId = ProviderTurnId.make("provider-turn-telemetry");
    const providerThreadId = ProviderThreadId.make("provider-thread-telemetry");
    const nodeId = NodeId.make("node-telemetry");
    const initial: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs: [run],
      telemetry: {
        turnCount: 1,
        stepCount: 2,
        totalInputTokens: 1_000,
        totalCachedInputTokens: 200,
        totalOutputTokens: 150,
        totalOutputDurationMs: 1_000,
        timedOutputTokens: 150,
        compactionCount: 1,
        subagentInputTokens: 500,
        subagentCachedInputTokens: 100,
        subagentOutputTokens: 80,
        subagentCount: 2,
      },
    };
    const runningTurn = {
      id: providerTurnId,
      providerThreadId,
      nodeId,
      runAttemptId: null,
      nativeTurnRef: null,
      ordinal: 2,
      status: "running" as const,
      startedAt: now,
      completedAt: null,
      tokenUsage: {
        usedTokens: 500,
        inputTokens: 400,
        cachedInputTokens: 100,
        outputTokens: 100,
        outputDurationMs: 600,
        updatedAt: "2026-06-20T00:00:00.000Z",
      },
    };
    const userItem = {
      id: TurnItemId.make("telemetry-user"),
      threadId,
      runId,
      nodeId,
      providerThreadId,
      providerTurnId,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 1,
      status: "completed" as const,
      title: null,
      startedAt: now,
      completedAt: now,
      updatedAt: now,
      type: "user_message" as const,
      messageId: MessageId.make("msg-telemetry-user"),
      inputIntent: "steer" as const,
      text: "hello",
      attachments: [],
      createdBy: "user" as const,
      creationSource: "web" as const,
    } as OrchestrationV2TurnItem;
    const stepOne = {
      ...commandItem("telemetry-step-1", "out", 2),
      providerTurnId,
      status: "running" as const,
    };
    const stepTwo = {
      ...commandItem("telemetry-step-2", "out", 3),
      providerTurnId,
      status: "completed" as const,
    };
    const standaloneRunning = {
      ...commandItem("telemetry-standalone", "out", 4),
      status: "running" as const,
    };

    const streaming = applyOrchestrationV2ProjectionEvents(initial, [
      {
        id: "ev-turn-start",
        type: "provider-turn.updated",
        threadId,
        occurredAt: now,
        payload: runningTurn,
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-user",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: userItem,
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-step-1",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: stepOne,
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-step-2",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: stepTwo,
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-standalone-run",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: standaloneRunning,
      } as OrchestrationV2DomainEvent,
    ]);
    expect(streaming?.telemetry).toEqual(initial.telemetry);

    const completedTurn = {
      ...runningTurn,
      status: "completed" as const,
      completedAt: now,
      turnTokenUsage: {
        usageScope: "main_agent" as const,
        usageStatus: "complete" as const,
        hasSubagents: false,
        inputTokens: 800,
        cachedInputTokens: 300,
        outputTokens: 250,
        outputDurationMs: 1_250,
        otherUsage: { inputTokens: 202_772, outputTokens: 2_553 },
      },
    };
    const afterCompletion = applyOrchestrationV2ProjectionEvent(streaming, {
      id: "ev-turn-complete",
      type: "provider-turn.updated",
      threadId,
      occurredAt: now,
      payload: completedTurn,
    } as OrchestrationV2DomainEvent);
    expect(afterCompletion?.telemetry).toEqual({
      turnCount: 2,
      stepCount: 4,
      totalInputTokens: 1_800,
      totalCachedInputTokens: 500,
      totalOutputTokens: 400,
      totalOutputDurationMs: 2_250,
      timedOutputTokens: 400,
      compactionCount: 1,
      totalCacheCreationTokens: 0,
      ttftSumMs: 0,
      ttftCount: 0,
      subagentCacheCreationTokens: 0,
      compactionUsage: { inputTokens: 202_772, outputTokens: 2_553 },
      subagentInputTokens: 500,
      subagentCachedInputTokens: 100,
      subagentOutputTokens: 80,
      subagentCount: 2,
    });

    const lateStep = { ...commandItem("telemetry-step-late", "late", 5), providerTurnId };
    const afterFollowUps = applyOrchestrationV2ProjectionEvents(afterCompletion, [
      {
        id: "ev-turn-adjust",
        type: "provider-turn.updated",
        threadId,
        occurredAt: now,
        payload: {
          ...completedTurn,
          turnTokenUsage: {
            ...completedTurn.turnTokenUsage,
            outputTokens: 300,
            outputDurationMs: 1_500,
            otherUsage: { inputTokens: 202_777, outputTokens: 2_554 },
          },
        },
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-late-step",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: lateStep,
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-late-step-dup",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: { ...lateStep, output: "updated" },
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-standalone-done",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: { ...standaloneRunning, status: "completed" },
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-standalone-dup",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: { ...standaloneRunning, status: "completed", output: "again" },
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-turn-without-usage-patch",
        type: "provider-turn.updated",
        threadId,
        occurredAt: now,
        payload: { ...completedTurn, turnTokenUsage: undefined, tokenUsage: undefined },
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-standalone-waiting",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: { ...commandItem("telemetry-step-waiting", "wait", 7), status: "waiting" },
      } as OrchestrationV2DomainEvent,
    ]);
    expect(afterFollowUps?.telemetry).toEqual({
      turnCount: 2,
      stepCount: 6,
      totalInputTokens: 1_800,
      totalCachedInputTokens: 500,
      totalOutputTokens: 450,
      totalOutputDurationMs: 2_500,
      timedOutputTokens: 450,
      compactionCount: 1,
      totalCacheCreationTokens: 0,
      ttftSumMs: 0,
      ttftCount: 0,
      subagentCacheCreationTokens: 0,
      compactionUsage: { inputTokens: 202_777, outputTokens: 2_554 },
      subagentInputTokens: 500,
      subagentCachedInputTokens: 100,
      subagentOutputTokens: 80,
      subagentCount: 2,
    });

    const afterWaitingCompleted = applyOrchestrationV2ProjectionEvents(afterFollowUps, [
      {
        id: "ev-standalone-waiting-done",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: { ...commandItem("telemetry-step-waiting", "wait", 7), status: "completed" },
      } as OrchestrationV2DomainEvent,
    ]);
    expect(afterWaitingCompleted?.telemetry?.stepCount).toBe(7);
  });

  it("tracks compactionCount transitions and keeps untimed turns out of timedOutputTokens", () => {
    const compactionItem = (status: "running" | "completed" | "failed") =>
      ({
        id: TurnItemId.make("telemetry-compaction-1"),
        threadId,
        runId,
        nodeId: NodeId.make("node-compact"),
        providerThreadId: null,
        providerTurnId: null,
        nativeItemRef: null,
        parentItemId: null,
        ordinal: 1,
        status,
        title: "Compact",
        startedAt: now,
        completedAt: status === "completed" ? now : null,
        updatedAt: now,
        type: "compaction" as const,
        driver: "codex" as const,
      }) as OrchestrationV2TurnItem;

    const afterRunning = applyOrchestrationV2ProjectionEvent(emptyProjection, {
      id: "ev-compact-run",
      type: "turn-item.updated",
      threadId,
      occurredAt: now,
      payload: compactionItem("running"),
    } as OrchestrationV2DomainEvent);
    expect(afterRunning?.telemetry?.compactionCount ?? 0).toBe(0);

    const afterCompleted = applyOrchestrationV2ProjectionEvents(afterRunning, [
      {
        id: "ev-compact-done",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: compactionItem("completed"),
      } as OrchestrationV2DomainEvent,
      {
        id: "ev-compact-done-dup",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: compactionItem("completed"),
      } as OrchestrationV2DomainEvent,
    ]);
    expect(afterCompleted?.telemetry?.compactionCount).toBe(1);
    const updateRun = (status: OrchestrationV2Run["status"]) =>
      ({
        id: "run-" + status,
        threadId,
        occurredAt: now,
        type: "run.updated",
        payload: { ...run, status },
      }) as OrchestrationV2DomainEvent;
    const updateCompact = (ordinal: number, owner: typeof runId | null, afterTokenCount = 0) =>
      ({
        id: "compact-" + ordinal,
        threadId,
        occurredAt: now,
        type: "turn-item.updated",
        payload: {
          ...compactionItem("completed"),
          id: TurnItemId.make("compact-" + ordinal),
          ordinal,
          runId: owner,
          beforeTokenCount: 100,
          afterTokenCount,
          trigger: "manual",
          summary: "not part of telemetry",
        },
      }) as OrchestrationV2DomainEvent;
    const newest = updateCompact(1, null);
    const latest = applyOrchestrationV2ProjectionEvents(emptyProjection, [
      updateCompact(10, null),
      ...["z", "a"].map(
        (id) =>
          ({
            ...newest,
            payload: {
              ...compactionItem("completed"),
              id: TurnItemId.make(id),
              completedAt: DateTime.makeUnsafe("2026-06-21T00:00:00.000Z"),
            },
          }) as OrchestrationV2DomainEvent,
      ),
    ]);
    expect(latest?.telemetry?.latestCompaction?.itemId).toBe("z");
    const rolledBack = applyOrchestrationV2ProjectionEvents(afterCompleted, [
      updateCompact(3, runId),
      updateCompact(2, null),
      updateRun("rolled_back"),
      updateRun("rolled_back"),
      updateCompact(4, runId),
      updateCompact(3, runId, 10),
    ]);
    expect(rolledBack?.telemetry?.compactionCount).toBe(1);
    expect(rolledBack?.telemetry?.latestCompaction).toEqual({
      itemId: "compact-2",
      runId: null,
      providerTurnId: null,
      beforeTokenCount: 100,
      afterTokenCount: 0,
      trigger: "manual",
      completedAt: now,
    });
    const restored = applyOrchestrationV2ProjectionEvents(rolledBack, [
      updateRun("completed"),
      updateRun("completed"),
      updateCompact(4, runId, 20),
      updateCompact(2, null),
    ]);
    expect(restored?.telemetry).toMatchObject({
      compactionCount: 4,
      latestCompaction: { itemId: "compact-4", afterTokenCount: 20 },
    });
    expect(afterCompleted?.telemetry?.latestCompaction?.itemId).toBe("telemetry-compaction-1");

    const afterReverted = applyOrchestrationV2ProjectionEvent(afterCompleted, {
      id: "ev-compact-fail",
      type: "turn-item.updated",
      threadId,
      occurredAt: now,
      payload: compactionItem("failed"),
    } as OrchestrationV2DomainEvent);
    expect(afterReverted?.telemetry?.compactionCount).toBe(0);
    expect(afterReverted?.telemetry?.latestCompaction).toBeUndefined();

    const untimedTurn = applyOrchestrationV2ProjectionEvent(afterReverted, {
      id: "ev-untimed-turn",
      type: "provider-turn.updated",
      threadId,
      occurredAt: now,
      payload: {
        id: ProviderTurnId.make("pt-untimed"),
        providerThreadId: ProviderThreadId.make("pthread-untimed"),
        nodeId: NodeId.make("node-untimed"),
        runAttemptId: null,
        nativeTurnRef: null,
        ordinal: 1,
        status: "completed" as const,
        startedAt: now,
        completedAt: now,
        turnTokenUsage: {
          usageScope: "main_agent" as const,
          usageStatus: "complete" as const,
          hasSubagents: false,
          inputTokens: 100,
          outputTokens: 75,
        },
      },
    } as OrchestrationV2DomainEvent);
    expect(untimedTurn?.telemetry?.totalOutputTokens).toBe(75);
    expect(untimedTurn?.telemetry?.timedOutputTokens).toBe(0);

    const unloadedLatestProjection: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs: [run],
      turnItems: [commandItem("window-latest", "ok", 300)],
      visibleTurnItems: [
        {
          position: 0,
          visibility: "local",
          sourceThreadId: threadId,
          sourceItemId: TurnItemId.make("window-latest"),
          item: commandItem("window-latest", "ok", 300),
        },
      ],
      telemetry: {
        turnCount: 3,
        stepCount: 5,
        totalInputTokens: 0,
        totalCachedInputTokens: 0,
        totalOutputTokens: 0,
        totalOutputDurationMs: 0,
        timedOutputTokens: 0,
        compactionCount: 1,
        latestCompaction: {
          itemId: TurnItemId.make("unloaded-compact"),
          runId,
          providerTurnId: null,
          trigger: "auto",
          beforeTokenCount: 120_000,
          completedAt: now,
        },
        subagentInputTokens: 0,
        subagentCachedInputTokens: 0,
        subagentOutputTokens: 0,
        subagentCount: 0,
      },
    };
    const older = applyOrchestrationV2ProjectionEvent(
      unloadedLatestProjection,
      {
        id: EventId.make("older-compact"),
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: {
          ...compactionItem("completed"),
          completedAt: DateTime.makeUnsafe("2026-06-19T00:00:00Z"),
        },
      },
      { partialTimeline: true, latestLocalTurnOrdinal: 300 },
    );
    expect(older?.telemetry?.latestCompaction?.itemId).toBe("unloaded-compact");

    const backfilled = applyOrchestrationV2ProjectionEvent(
      unloadedLatestProjection,
      {
        id: "ev-compact-backfill",
        type: "turn-item.updated",
        threadId,
        occurredAt: now,
        payload: {
          ...compactionItem("completed"),
          id: TurnItemId.make("unloaded-compact"),
          ordinal: 50,
          runId,
          beforeTokenCount: 120_000,
          afterTokenCount: 35_000,
        },
      } as OrchestrationV2DomainEvent,
      { partialTimeline: true, latestLocalTurnOrdinal: 300 },
    );
    expect(backfilled?.telemetry?.compactionCount).toBe(1);
    expect(backfilled?.telemetry?.stepCount).toBe(5);
    expect(backfilled?.telemetry?.latestCompaction?.afterTokenCount).toBe(35_000);

    const rolledBackUnloaded = applyOrchestrationV2ProjectionEvent(
      unloadedLatestProjection,
      updateRun("rolled_back"),
      { partialTimeline: true, latestLocalTurnOrdinal: 300 },
    );
    expect(rolledBackUnloaded?.telemetry?.compactionCount).toBe(0);
    expect(rolledBackUnloaded?.telemetry?.latestCompaction).toBeUndefined();

    const idleCompactionInPartial = applyOrchestrationV2ProjectionEvent(
      rolledBackUnloaded,
      updateCompact(1, null, 28_000),
      { partialTimeline: true, latestLocalTurnOrdinal: 300 },
    );
    expect(idleCompactionInPartial?.telemetry?.compactionCount).toBe(1);
    expect(idleCompactionInPartial?.telemetry?.latestCompaction).toMatchObject({
      itemId: "compact-1",
      afterTokenCount: 28_000,
    });
  });

  function rollbackFixture() {
    const ptId = ProviderThreadId.make("pt-rb");
    const node1 = NodeId.make("node-rb-1");
    const attempt1 = RunAttemptId.make("attempt-rb-1");
    const turn1Id = ProviderTurnId.make("turn-rb-1");
    const completedTurn = {
      id: turn1Id,
      providerThreadId: ptId,
      nodeId: node1,
      runAttemptId: attempt1,
      nativeTurnRef: null,
      ordinal: 1,
      status: "completed" as const,
      startedAt: now,
      completedAt: now,
      turnTokenUsage: {
        usageScope: "main_agent" as const,
        usageStatus: "complete" as const,
        hasSubagents: false,
        inputTokens: 400,
        cachedInputTokens: 100,
        outputTokens: 80,
        outputDurationMs: 500,
      },
    };
    const base: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs: [run],
      attempts: [
        {
          id: attempt1,
          runId,
          attemptOrdinal: 1,
          providerInstanceId: ProviderInstanceId.make("codex"),
          providerThreadId: ptId,
          providerTurnId: turn1Id,
          rootNodeId: node1,
          reason: "initial",
          status: "completed",
          startedAt: now,
          completedAt: now,
        },
      ],
      nodes: [
        {
          id: node1,
          threadId,
          runId,
          parentNodeId: null,
          rootNodeId: node1,
          kind: "root_turn",
          status: "completed",
          countsForRun: true,
          providerThreadId: ptId,
          providerTurnId: turn1Id,
          nativeItemRef: null,
          runtimeRequestId: null,
          checkpointScopeId: null,
          startedAt: now,
          completedAt: now,
        },
      ],
      providerTurns: [completedTurn],
      turnItems: [{ ...commandItem("rb-step-1", "ok", 1), providerTurnId: turn1Id }],
      telemetry: {
        turnCount: 1,
        stepCount: 1,
        totalInputTokens: 400,
        totalCachedInputTokens: 100,
        totalOutputTokens: 80,
        totalOutputDurationMs: 500,
        timedOutputTokens: 80,
        compactionCount: 0,
        subagentInputTokens: 0,
        subagentCachedInputTokens: 0,
        subagentOutputTokens: 0,
        subagentCount: 0,
      },
    };

    const report = (payload: OrchestrationV2ThreadProjection["providerTurns"][number]) => ({
      id: EventId.make("report-" + payload.id),
      type: "provider-turn.updated" as const,
      threadId,
      occurredAt: now,
      payload,
    });
    const changeRun = (status: OrchestrationV2Run["status"]) => ({
      id: EventId.make("run-" + status),
      type: "run.updated" as const,
      threadId,
      occurredAt: now,
      payload: { ...run, status },
    });
    return { base, completedTurn, report, changeRun };
  }

  it("counts a compaction once when both its turn and owning run roll back", () => {
    const { base, completedTurn, report, changeRun } = rollbackFixture();
    const compactItem = {
      id: TurnItemId.make("owned-compaction"),
      threadId,
      type: "compaction" as const,
      driver: ProviderDriverKind.make("codex"),
      providerThreadId: completedTurn.providerThreadId,
      providerTurnId: completedTurn.id,
      runId: null,
      nodeId: completedTurn.nodeId,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 2,
      status: "completed" as const,
      title: null,
      startedAt: now,
      completedAt: now,
      updatedAt: now,
    };
    const withCompact = applyOrchestrationV2ProjectionEvent(base, {
      id: EventId.make("compact-by-turn"),
      type: "turn-item.updated",
      threadId,
      occurredAt: now,
      payload: compactItem,
    });
    expect(withCompact?.telemetry?.latestCompaction?.itemId).toBe(compactItem.id);
    const withoutCompact = applyOrchestrationV2ProjectionEvents(withCompact, [
      report({ ...completedTurn, status: "rolled_back" }),
      changeRun("rolled_back"),
      report(completedTurn),
    ]);
    expect(withoutCompact?.telemetry?.compactionCount).toBe(0);
    expect(withoutCompact?.telemetry?.latestCompaction).toBeUndefined();
    const restoredCompact = applyOrchestrationV2ProjectionEvent(
      withoutCompact,
      changeRun("completed"),
    );
    expect(restoredCompact?.telemetry?.compactionCount).toBe(1);
    expect(restoredCompact?.telemetry?.latestCompaction?.itemId).toBe(compactItem.id);
  });

  it("reverses native cache, compaction and TTFT deltas while ignoring local commands", () => {
    const { base, completedTurn, report, changeRun } = rollbackFixture();
    const otherUsage = {
      inputTokens: 60,
      outputTokens: 3,
      cachedInputTokens: 25,
      cacheCreationTokens: 10,
    };
    const compact = { ...otherUsage, inputTokens: 70, cacheCreationTokens: 12 };
    const measured = {
      ...completedTurn,
      turnTokenUsage: {
        ...completedTurn.turnTokenUsage,
        hasSubagents: true,
        cacheCreationTokens: 50,
        ttftMs: 42,
        otherUsage,
        compactionUsage: compact,
      },
    };
    const local = {
      ...measured,
      id: ProviderTurnId.make("local"),
      turnTokenUsage: { ...measured.turnTokenUsage, localCommand: true, totalCostUsd: 5 },
      usageEstimate: { estimatedCostUsd: 5, cacheSavingsUsd: 2 },
    };
    const settled = applyOrchestrationV2ProjectionEvents(base, [
      report(measured),
      report(measured),
      report(local),
    ]);
    expect(settled?.telemetry).toMatchObject({
      turnCount: 1,
      totalCacheCreationTokens: 50,
      ttftSumMs: 42,
      ttftCount: 1,
      subagentInputTokens: 60,
      subagentCachedInputTokens: 25,
      subagentCacheCreationTokens: 10,
      subagentOutputTokens: 3,
      compactionUsage: compact,
    });
    expect(settled?.telemetry?.partialCost).toBeUndefined();
    const undone = applyOrchestrationV2ProjectionEvent(settled, changeRun("rolled_back"));
    expect(undone?.telemetry).toMatchObject({
      turnCount: 0,
      totalCacheCreationTokens: 0,
      ttftCount: 0,
      ttftSumMs: 0,
      subagentInputTokens: 0,
      subagentCachedInputTokens: 0,
      subagentCacheCreationTokens: 0,
      subagentOutputTokens: 0,
    });
    expect(undone?.telemetry?.compactionUsage).toBeUndefined();
    const restored = applyOrchestrationV2ProjectionEvent(undone, changeRun("completed"));
    expect(restored?.telemetry).toEqual(settled?.telemetry);
    const corrected = applyOrchestrationV2ProjectionEvent(
      restored,
      report({
        ...measured,
        turnTokenUsage: { ...measured.turnTokenUsage, hasSubagents: false },
      }),
    );
    expect(corrected?.telemetry).toMatchObject({
      subagentInputTokens: 0,
      subagentCachedInputTokens: 0,
      subagentCacheCreationTokens: 0,
      subagentOutputTokens: 0,
      compactionUsage: compact,
    });
  });

  it("rolls back providerTurns telemetry on run rollback and excludes rolled_back turns", () => {
    const { base, completedTurn } = rollbackFixture();
    const independent = {
      ...completedTurn,
      id: ProviderTurnId.make("independent"),
      nodeId: NodeId.make("other-node"),
      runAttemptId: null,
      ordinal: 2,
      usageEstimate: { estimatedCostUsd: 6, cacheSavingsUsd: 3 },
    };
    const mixed = {
      ...base,
      providerTurns: [completedTurn, independent],
      telemetry: { ...base.telemetry!, turnCount: 2, partialCost: independent.usageEstimate },
    };
    const dirty = {
      ...completedTurn,
      turnTokenUsage: { ...completedTurn.turnTokenUsage, outputTokens: 800 },
    };
    const withoutOutlier = applyOrchestrationV2ProjectionEvent(
      {
        ...mixed,
        providerTurns: [dirty, independent],
        telemetry: { ...mixed.telemetry, totalOutputTokens: 880 },
      },
      {
        id: EventId.make("rollback-outlier"),
        type: "run.updated",
        threadId,
        occurredAt: now,
        payload: { ...run, status: "rolled_back" },
      },
    );
    const validTiming = { timedOutputTokens: 80, totalOutputDurationMs: 500 };
    expect(withoutOutlier?.telemetry).toMatchObject({ ...validTiming, totalOutputTokens: 80 });
    const withOutlier = applyOrchestrationV2ProjectionEvent(withoutOutlier, {
      id: EventId.make("restore-outlier"),
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: run,
    });
    expect(withOutlier?.telemetry).toMatchObject({ ...validTiming, totalOutputTokens: 880 });

    const rollbackCost = applyOrchestrationV2ProjectionEvent(mixed, {
      id: EventId.make("rollback-cost"),
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: { ...run, status: "rolled_back" },
    });
    expect(rollbackCost?.telemetry).toMatchObject(independent.usageEstimate);
    expect(rollbackCost?.telemetry?.partialCost).toBeUndefined();
    const restoreCost = applyOrchestrationV2ProjectionEvent(rollbackCost, {
      id: EventId.make("restore-cost"),
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: run,
    });
    expect(restoreCost?.telemetry?.estimatedCostUsd).toBeUndefined();
    expect(restoreCost?.telemetry?.partialCost).toEqual(independent.usageEstimate);

    const rolledBack = applyOrchestrationV2ProjectionEvent(base, {
      id: EventId.make("ev-run-rb"),
      type: "run.updated",
      threadId,
      occurredAt: now,
      payload: { ...run, status: "rolled_back" },
    });
    expect(rolledBack?.telemetry).toMatchObject({
      turnCount: 0,
      stepCount: 0,
      totalInputTokens: 0,
      totalCachedInputTokens: 0,
      totalOutputTokens: 0,
      totalOutputDurationMs: 0,
      timedOutputTokens: 0,
    });

    // Late provider-turn update for a rolled-back run or status="rolled_back" must not count.
    const lateOnRolledBackRun = applyOrchestrationV2ProjectionEvent(rolledBack, {
      id: EventId.make("ev-turn-late-rb"),
      type: "provider-turn.updated",
      threadId,
      occurredAt: now,
      payload: { ...completedTurn, status: "completed" },
    });
    expect(lateOnRolledBackRun?.telemetry?.turnCount).toBe(0);

    // Direct provider-turn transition to status="rolled_back" subtracts its telemetry.
    const directTurnRollback = applyOrchestrationV2ProjectionEvent(base, {
      id: EventId.make("ev-turn-direct-rb"),
      type: "provider-turn.updated",
      threadId,
      occurredAt: now,
      payload: { ...completedTurn, status: "rolled_back" },
    });
    expect(directTurnRollback?.telemetry).toMatchObject({
      turnCount: 0,
      stepCount: 0,
      totalInputTokens: 0,
      totalOutputTokens: 0,
    });
  });

  it("drops stale contextUsage when nativeThreadRef rebinds or lastRunOrdinal rewinds on reconnect/rollback", () => {
    const codexDriver = ProviderDriverKind.make("codex");
    const update = (
      id: string,
      overrides: Partial<OrchestrationV2ProviderThread>,
      eventRunId?: RunId,
    ) => ({
      id: EventId.make(id),
      type: "provider-thread.updated" as const,
      threadId,
      ...(eventRunId === undefined ? {} : { runId: eventRunId }),
      occurredAt: now,
      payload: {
        id: ProviderThreadId.make("pt-reconnect"),
        driver: codexDriver,
        providerInstanceId: ProviderInstanceId.make("codex"),
        providerSessionId: null,
        appThreadId: threadId,
        ownerNodeId: null,
        nativeThreadRef: null,
        nativeConversationHeadRef: null,
        status: "idle" as const,
        firstRunOrdinal: 1,
        lastRunOrdinal: 1,
        handoffIds: [],
        forkedFrom: null,
        pendingBackgroundTasks: [],
        contextUsage: null,
        nativeMetadata: null,
        goal: null,
        createdAt: now,
        updatedAt: now,
        ...overrides,
      },
    });
    const active = applyOrchestrationV2ProjectionEvent(
      emptyProjection,
      update("init", {
        nativeThreadRef: { driver: codexDriver, nativeId: "native-1", strength: "strong" },
        lastRunOrdinal: 2,
        contextUsage: { usedTokens: 90_000, maxTokens: 200_000 },
      }),
    );
    // Same native thread reconnect retains contextUsage across null roster frame.
    const sameNativeReconnect = applyOrchestrationV2ProjectionEvent(
      active,
      update("same-native", {
        nativeThreadRef: { driver: codexDriver, nativeId: "native-1", strength: "strong" },
        lastRunOrdinal: 2,
        contextUsage: null,
      }),
    );
    expect(sameNativeReconnect?.providerThreads[0]?.contextUsage).toEqual({
      usedTokens: 90_000,
      maxTokens: 200_000,
    });
    // Native thread switch clears stale usage instead of carrying over old native tokens.
    const reboundNative = applyOrchestrationV2ProjectionEvent(
      sameNativeReconnect,
      update("rebound-native", {
        nativeThreadRef: { driver: codexDriver, nativeId: "native-2", strength: "strong" },
        lastRunOrdinal: 2,
        contextUsage: null,
      }),
    );
    expect(reboundNative?.providerThreads[0]?.contextUsage).toBeNull();
    // Rollback ordinal rewind also drops stale usage from rolled-back runs.
    const rewound = applyOrchestrationV2ProjectionEvent(
      sameNativeReconnect,
      update("rollback-rewind", {
        nativeThreadRef: { driver: codexDriver, nativeId: "native-1", strength: "strong" },
        lastRunOrdinal: 1,
        contextUsage: null,
      }),
    );
    expect(rewound?.providerThreads[0]?.contextUsage).toBeNull();
  });
});
