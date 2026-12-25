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
  ProviderInstanceId,
  NodeId,
  ProviderThreadId,
  ProviderTurnId,
  RunId,
  ThreadId,
  TurnItemId,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";

import {
  applyOrchestrationV2ProjectionEvent,
  applyOrchestrationV2ProjectionEvents,
  getProjectionArrayReplacementIndex,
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

  it("handles empty, single-event, and large batches equivalently while preserving replacement hints", () => {
    const items = Array.from({ length: 30 }, (_, index) =>
      commandItem(`batch-item-${index}`, "init", index),
    );
    const initial: OrchestrationV2ThreadProjection = {
      ...emptyProjection,
      runs: [run],
      turnItems: items,
      visibleTurnItems: items.map((item, position) => ({
        item,
        position,
        visibility: "local",
        sourceThreadId: threadId,
        sourceItemId: item.id,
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
    const unknown = applyOrchestrationV2ProjectionEvent(next, settled(3));
    expect(unknown?.telemetry?.estimatedCostUsd).toBeUndefined();
    expect(unknown?.telemetry?.cacheSavingsUsd).toBeUndefined();
    expect(
      applyOrchestrationV2ProjectionEvent(unknown, settled(3, 2))?.telemetry?.estimatedCostUsd,
    ).toBe(12);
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
      subagentInputTokens: 203_272,
      subagentCachedInputTokens: 100,
      subagentOutputTokens: 2_633,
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
      subagentInputTokens: 203_277,
      subagentCachedInputTokens: 100,
      subagentOutputTokens: 2_634,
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
});
