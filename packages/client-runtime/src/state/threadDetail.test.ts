import {
  CheckpointId,
  CheckpointRef,
  CheckpointScopeId,
  EnvironmentId,
  EventId,
  MessageId,
  NodeId,
  RunId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2Checkpoint,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import { describe, expect, it } from "@effect/vitest";
import { vi } from "vite-plus/test";
import * as DateTime from "effect/DateTime";
import * as Option from "effect/Option";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";

import { analyzeComposerContext } from "../handoff.ts";
import { v2Now, v2Projection, v2ThreadId } from "./orchestrationV2TestFixtures.ts";
import { applyOrchestrationV2ProjectionEvent } from "./orchestrationV2Projection.ts";
import type { ThreadStructureVisibleTurnItem } from "./models.ts";
import {
  createEnvironmentThreadDetailAtoms,
  deriveWorkspaceMutationId,
  sameThreadStructure,
} from "./threadDetail.ts";
import { mergeOlderHistoryIntoProjection } from "./threadHistoryMerge.ts";
import { EMPTY_ENVIRONMENT_THREAD_STATE } from "./threadState.ts";

const later = DateTime.makeUnsafe("2026-06-20T00:00:01.000Z");

const assistant: OrchestrationV2TurnItem = {
  id: TurnItemId.make("item-assistant"),
  threadId: v2ThreadId,
  runId: RunId.make("run-1"),
  nodeId: null,
  providerThreadId: null,
  providerTurnId: null,
  nativeItemRef: null,
  parentItemId: null,
  ordinal: 1,
  status: "running",
  title: null,
  startedAt: v2Now,
  completedAt: null,
  updatedAt: v2Now,
  type: "assistant_message",
  messageId: MessageId.make("message-assistant"),
  text: "Hel",
  streaming: true,
};

const assistantMessage: OrchestrationV2ConversationMessage = {
  createdBy: "agent",
  creationSource: "provider",
  id: MessageId.make("message-assistant"),
  threadId: v2ThreadId,
  runId: RunId.make("run-1"),
  nodeId: null,
  role: "assistant",
  text: "Hel",
  attachments: [],
  streaming: true,
  createdAt: v2Now,
  updatedAt: v2Now,
};

it("restores links from paged messages in timeline order and preserves live messages", () => {
  const live = withItem(assistant);
  const older = (index: number) =>
    withItem({
      ...assistant,
      id: TurnItemId.make("item-" + index),
      messageId: MessageId.make("message-" + index),
      text: "[report](report-" + index + ".md)",
      status: "completed",
      streaming: false,
    }).visibleTurnItems[0]!;
  const stale = withItem({ ...assistant, text: "old", streaming: false }).visibleTurnItems[0]!;
  const preview = mergeOlderHistoryIntoProjection(live, [older(1), older(3), stale]);
  const page = [older(1), older(2), older(3), stale];
  const merged = mergeOlderHistoryIntoProjection(preview, page);
  expect(merged.messages.map((message) => message.text)).toEqual([
    "[report](report-1.md)",
    "[report](report-2.md)",
    "[report](report-3.md)",
    "Hel",
  ]);
  expect(merged.messages[0]).toMatchObject({ role: "assistant", streaming: false });
  expect(merged.messages.at(-1)).toBe(assistantMessage);
  expect(mergeOlderHistoryIntoProjection(merged, page)).toBe(merged);
});

it("fills a missing message from the live row and ignores inherited history", () => {
  const live = { ...withItem(assistant), messages: [] };
  const page = withItem({ ...assistant, text: "stale", streaming: false }).visibleTurnItems;
  const restored = mergeOlderHistoryIntoProjection(live, page);
  expect(restored.messages).toEqual([assistantMessage]);
  expect(restored.visibleTurnItems).toBe(live.visibleTurnItems);
  expect(restored.turnItems).toBe(live.turnItems);
  const parent = ThreadId.make("parent");
  const inherited = {
    ...page[0]!,
    sourceThreadId: parent,
    visibility: "inherited" as const,
    item: { ...assistant, threadId: parent, messageId: MessageId.make("parent-message") },
  };
  expect(mergeOlderHistoryIntoProjection(restored, [inherited]).messages).toBe(restored.messages);
});

function withItem(
  item: OrchestrationV2TurnItem,
  updatedAt = v2Now,
  message: OrchestrationV2ConversationMessage = assistantMessage,
) {
  return {
    ...v2Projection,
    messages: [message],
    turnItems: [item],
    visibleTurnItems: [
      {
        position: 0,
        visibility: "local" as const,
        sourceThreadId: v2ThreadId,
        sourceItemId: item.id,
        item,
      },
    ],
    updatedAt,
  };
}

describe("sameThreadStructure", () => {
  const before = withItem(assistant);

  it("holds through streamed text", () => {
    const next = withItem({ ...assistant, text: "Hello", updatedAt: later }, later, {
      ...assistantMessage,
      text: "Hello",
      updatedAt: later,
    });
    expect(sameThreadStructure(before, next)).toBe(true);
  });

  it("sees the item finish streaming", () => {
    const next = withItem({ ...assistant, text: "Hello", streaming: false, status: "completed" });
    expect(sameThreadStructure(before, next)).toBe(false);
    const message = { ...assistantMessage, text: "Hello", streaming: false };
    expect(sameThreadStructure(before, withItem(assistant, v2Now, message))).toBe(false);
  });

  it("sees a new item", () => {
    const next = { ...before, turnItems: [assistant, { ...assistant, id: TurnItemId.make("b") }] };
    expect(sameThreadStructure(before, next)).toBe(false);
  });

  it("sees other fields change on a streaming item", () => {
    const next = withItem({ ...assistant, text: "Hello", title: "Answer" });
    expect(sameThreadStructure(before, next)).toBe(false);
  });

  it("holds through a visit mark", () => {
    const thread = { ...before.thread, lastVisitedAt: later, updatedAt: later };
    expect(sameThreadStructure(before, { ...before, thread })).toBe(true);
  });

  it("sees other thread changes", () => {
    const thread = { ...before.thread, title: "Renamed" };
    expect(sameThreadStructure(before, { ...before, thread })).toBe(false);
  });

  it("sees changes outside the turn items", () => {
    expect(sameThreadStructure(before, { ...before, runs: [] })).toBe(false);
  });

  it("sees deleted optional top-level keys", () => {
    const withTelemetry: OrchestrationV2ThreadProjection = {
      ...before,
      telemetry: {
        turnCount: 1,
        stepCount: 0,
        totalInputTokens: 10,
        totalCachedInputTokens: 0,
        totalOutputTokens: 5,
        totalOutputDurationMs: 0,
        timedOutputTokens: 0,
        compactionCount: 0,
        subagentInputTokens: 0,
        subagentCachedInputTokens: 0,
        subagentOutputTokens: 0,
        subagentCount: 0,
      },
    };
    const { telemetry: _removed, ...withoutTelemetry } = withTelemetry;
    expect(sameThreadStructure(withTelemetry, withoutTelemetry)).toBe(false);
    expect(sameThreadStructure(withoutTelemetry, withTelemetry)).toBe(false);
  });
});

describe("lastVisitedAtAtom", () => {
  it("follows a visit mark the quiet thread holds through", () => {
    const projection = withItem(assistant);
    const state = Atom.make(
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(projection) }),
    );
    const details = createEnvironmentThreadDetailAtoms(() => state);
    const ref = { environmentId: EnvironmentId.make("env"), threadId: v2ThreadId };
    const registry = AtomRegistry.make();
    const unmountQuiet = registry.mount(details.quietThreadAtom(ref));
    const unmountVisit = registry.mount(details.lastVisitedAtAtom(ref));
    const quietBefore = registry.get(details.quietThreadAtom(ref));

    const visited = { ...projection, thread: { ...projection.thread, lastVisitedAt: later } };
    registry.set(
      state,
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(visited) }),
    );

    expect(registry.get(details.quietThreadAtom(ref))).toBe(quietBefore);
    expect(registry.get(details.lastVisitedAtAtom(ref))).toBe(later);
    unmountQuiet();
    unmountVisit();
    registry.dispose();
  });
});

describe("quietThreadAtom", () => {
  const ref = { environmentId: EnvironmentId.make("environment-1"), threadId: v2ThreadId };

  function setup(initial: OrchestrationV2ThreadProjection) {
    const stateAtom = Atom.make(
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(initial) }),
    );
    const quietAtom = createEnvironmentThreadDetailAtoms(() => stateAtom).quietThreadAtom(ref);
    const registry = AtomRegistry.make();
    registry.mount(quietAtom);
    return {
      read: () => registry.get(quietAtom),
      [Symbol.dispose]: () => registry.dispose(),
      push: (projection: OrchestrationV2ThreadProjection | null) =>
        registry.set(
          stateAtom,
          AsyncResult.success({
            ...EMPTY_ENVIRONMENT_THREAD_STATE,
            data: Option.fromNullishOr(projection),
          }),
        ),
    };
  }

  it("keeps the same value through streamed text", () => {
    const thread = setup(withItem(assistant));
    const first = thread.read();
    thread.push(withItem({ ...assistant, text: "Hello", updatedAt: later }, later));
    thread.push(withItem({ ...assistant, text: "Hello there", updatedAt: later }, later));
    expect(thread.read()).toBe(first);
  });

  it("passes a structure change on", () => {
    const thread = setup(withItem(assistant));
    const first = thread.read();
    thread.push(withItem({ ...assistant, text: "Hello", updatedAt: later }, later));
    thread.push(withItem({ ...assistant, text: "Hello", status: "completed", streaming: false }));
    const next = thread.read();
    expect(next).not.toBe(first);
    expect(next?.projection.turnItems[0]).toMatchObject({ status: "completed", streaming: false });
  });

  it("retains only nonblank settled output as handoff evidence when older messages are absent", () => {
    const page = (text: string) => ({
      ...withItem({ ...assistant, text, streaming: false, status: "completed" }),
      messages: [],
    });
    using thread = setup(page("   "));
    const evidence = () => analyzeComposerContext(thread.read()!.projection).analysis.contextRunIds;
    expect(evidence().size).toBe(0);
    thread.push(page("partial answer"));
    expect(evidence()).toEqual(new Set([assistant.runId]));
    expect(thread.read()?.projection.turnItems[0]).not.toHaveProperty("text");
    thread.push(page(""));
    expect(evidence().size).toBe(0);
  });

  it("discards structure held before the thread resets", () => {
    const initial = withItem(assistant);
    using thread = setup(initial);
    const first = thread.read();
    thread.push(replaceItem(initial, { ...assistant, text: "Hello" }));
    expect(thread.read()).toBe(first);
    thread.push(null);
    expect(thread.read()).toBeNull();
    const reset = withItem({ ...assistant, title: "Restored", text: "New snapshot" });
    thread.push(reset);
    expect(thread.read()).not.toBe(first);
    expect(thread.read()?.projection.turnItems[0]).toMatchObject({ title: "Restored" });
    thread.push(replaceItem(reset, { ...assistant, title: "Restored", text: "More text" }));
    expect(thread.read()?.projection.turnItems[0]).toMatchObject({ title: "Restored" });
  });

  it("leaves out the fields that streaming moves", () => {
    const thread = setup(withItem(assistant));
    const projection = thread.read()?.projection;
    expect(projection).not.toHaveProperty("updatedAt");
    expect(projection?.thread).not.toHaveProperty("updatedAt");
    expect(projection?.thread).not.toHaveProperty("lastVisitedAt");
    expect(projection?.turnItems[0]).not.toHaveProperty("text");
    expect(projection?.turnItems[0]).not.toHaveProperty("updatedAt");
    expect(projection?.visibleTurnItems[0]?.item).not.toHaveProperty("text");
    expect(projection?.visibleTurnItems[0]?.item).toMatchObject({
      messageId: assistant.messageId,
      streaming: true,
    });
  });
});

describe("timelineVisibleTurnItemsAtom", () => {
  const ref = { environmentId: EnvironmentId.make("environment-1"), threadId: v2ThreadId };

  it("keeps the published rows without rescanning them across consecutive deltas", () => {
    const initial = withItem(assistant);
    const state = (projection: OrchestrationV2ThreadProjection) =>
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(projection) });
    const stateAtom = Atom.make(state(initial));
    const details = createEnvironmentThreadDetailAtoms(() => stateAtom);
    const timeline = details.timelineVisibleTurnItemsAtom(ref);
    const registry = AtomRegistry.make();
    const notify = vi.fn();
    registry.subscribe(timeline, notify);
    const first = registry.get(timeline);
    using scan = vi.spyOn(first, "every");
    const one = replaceItem(initial, { ...assistant, text: "Hell" });
    const two = replaceItem(one, { ...assistant, text: "Hello" });
    for (const next of [one, two]) {
      registry.set(stateAtom, state(next));
      expect(registry.get(timeline)).toBe(first);
      expect(registry.get(details.visibleTurnItemsAtom(ref))).toBe(next.visibleTurnItems);
    }
    expect(notify).not.toHaveBeenCalled();
    expect(scan).not.toHaveBeenCalled();

    const titled = replaceItem(two, { ...assistant, text: "Hello!", title: "Reply" });
    registry.set(stateAtom, state(titled));
    expect(registry.get(timeline)).toBe(titled.visibleTurnItems);
    expect(notify).toHaveBeenCalledTimes(1);
    registry.set(stateAtom, state(one));
    expect(registry.get(timeline)).toBe(one.visibleTurnItems);
    expect(notify).toHaveBeenCalledTimes(2);
    const older = { ...assistant, id: TurnItemId.make("older"), ordinal: 0 };
    const page = mergeOlderHistoryIntoProjection(two, withItem(older).visibleTurnItems);
    registry.set(stateAtom, state(page));
    expect(registry.get(timeline)).toBe(page.visibleTurnItems);
    expect(notify).toHaveBeenCalledTimes(3);
    registry.dispose();
  });

  it("holds through streamed assistant text while the message reads its own text", () => {
    const stateAtom = Atom.make(
      AsyncResult.success({
        ...EMPTY_ENVIRONMENT_THREAD_STATE,
        data: Option.some<OrchestrationV2ThreadProjection>(withItem(assistant)),
      }),
    );
    const details = createEnvironmentThreadDetailAtoms(() => stateAtom);
    const timelineAtom = details.timelineVisibleTurnItemsAtom(ref);
    const textAtom = details.assistantMessageTextAtom(ref, assistant.id);
    const registry = AtomRegistry.make();
    registry.mount(timelineAtom);
    registry.mount(textAtom);
    const push = (item: OrchestrationV2TurnItem) =>
      registry.set(
        stateAtom,
        AsyncResult.success({
          ...EMPTY_ENVIRONMENT_THREAD_STATE,
          data: Option.some(withItem(item, later)),
        }),
      );
    const first = registry.get(timelineAtom);

    push({ ...assistant, text: "Hello", updatedAt: later });
    expect(registry.get(timelineAtom)).toBe(first);
    expect(registry.get(textAtom)).toBe("Hello");

    push({ ...assistant, text: "Hello", streaming: false, status: "completed" });
    expect(registry.get(timelineAtom)[0]?.item).toMatchObject({ text: "Hello", streaming: false });
    registry.dispose();
  });
});

it("only compares replaced entries in a streamed reducer delta", () => {
  const size = 100;
  let slotReads = 0;
  const countReads = <T>(items: ReadonlyArray<T>): ReadonlyArray<T> =>
    new Proxy(items, {
      get(target, key, receiver) {
        if (typeof key === "string" && /^\d+$/.test(key)) slotReads++;
        return Reflect.get(target, key, receiver);
      },
    });
  const items = Array.from({ length: size }, (_, index) => ({
    ...assistant,
    id: TurnItemId.make(`item-${index}`),
    ordinal: index,
  }));
  const before = {
    ...v2Projection,
    turnItems: countReads(items),
    visibleTurnItems: countReads(
      items.map((item, position) => ({
        item,
        position,
        visibility: "local" as const,
        sourceThreadId: v2ThreadId,
        sourceItemId: item.id,
      })),
    ),
  };
  const next = applyOrchestrationV2ProjectionEvent(before, {
    id: EventId.make("text-delta"),
    type: "turn-item.updated",
    threadId: v2ThreadId,
    occurredAt: later,
    payload: { ...items.at(-1)!, text: "Hello", updatedAt: later },
  });
  slotReads = 0;

  expect(sameThreadStructure(before, next!)).toBe(true);
  expect(slotReads).toBeLessThanOrEqual(2);
});

describe("derived thread state through a streamed message", () => {
  const ref = { environmentId: EnvironmentId.make("environment-1"), threadId: v2ThreadId };
  const runId = RunId.make("run-1");
  const streamed: OrchestrationV2ConversationMessage = {
    id: MessageId.make("message-assistant"),
    threadId: v2ThreadId,
    runId,
    nodeId: null,
    role: "assistant",
    text: "Hel",
    attachments: [],
    streaming: true,
    createdBy: "agent",
    creationSource: "provider",
    createdAt: v2Now,
    updatedAt: v2Now,
  };
  const queuedMessage: OrchestrationV2ConversationMessage = {
    ...streamed,
    id: MessageId.make("message-queued"),
    runId: RunId.make("run-2"),
    role: "user",
    text: "Then run the tests",
    streaming: false,
    createdBy: "user",
    creationSource: "mobile",
  };
  const queuedRun: OrchestrationV2Run = {
    id: RunId.make("run-2"),
    threadId: v2ThreadId,
    ordinal: 2,
    providerInstanceId: v2Projection.thread.providerInstanceId,
    modelSelection: v2Projection.thread.modelSelection,
    providerThreadId: null,
    userMessageId: queuedMessage.id,
    rootNodeId: null,
    activeAttemptId: null,
    status: "queued",
    requestedAt: v2Now,
    startedAt: null,
    completedAt: null,
    checkpointId: null,
    contextHandoffId: null,
  };
  const checkpoint = (ordinal: number): OrchestrationV2Checkpoint => ({
    id: CheckpointId.make(`checkpoint-${ordinal}`),
    threadId: v2ThreadId,
    scopeId: CheckpointScopeId.make("scope"),
    runId,
    nodeId: NodeId.make("node"),
    parentCheckpointId: null,
    ordinalWithinScope: ordinal,
    appRunOrdinal: ordinal,
    ref: CheckpointRef.make(`refs/coop/checkpoint-${ordinal}`),
    status: "ready",
    files: [],
    capturedAt: v2Now,
  });
  const initial: OrchestrationV2ThreadProjection = {
    ...v2Projection,
    runs: [queuedRun],
    messages: [streamed, queuedMessage],
    checkpoints: [checkpoint(1)],
  };

  const oldCheckpoint = {
    ...assistant,
    type: "checkpoint" as const,
    status: "completed" as const,
    checkpointId: checkpoint(1).id,
    scopeId: checkpoint(1).scopeId,
    files: [{ path: "old", kind: "modified", additions: 5, deletions: 2 }],
    filesTotal: { count: 300, additions: 500, deletions: 200 },
  };

  it("merges an unloaded checkpoint using live files and totals, leaving fork rows alone", () => {
    const files = [{ path: "new", oldPath: "old", kind: "renamed", additions: 1, deletions: 0 }];
    const parent = ThreadId.make("parent");
    const [local] = withItem(oldCheckpoint).visibleTurnItems;
    const inherited = {
      ...local!,
      visibility: "inherited" as const,
      sourceThreadId: parent,
      item: { ...oldCheckpoint, threadId: parent },
    };
    for (const totals of [{ count: 210, additions: 250, deletions: 5 }, undefined]) {
      const payload = { ...checkpoint(1), files, ...(totals && { filesTotal: totals }) };
      const live = applyOrchestrationV2ProjectionEvent(initial, {
        id: EventId.make("recaptured"),
        type: "checkpoint.captured",
        threadId: v2ThreadId,
        occurredAt: later,
        payload,
      })!;
      const page = [inherited, local!];
      const merged = mergeOlderHistoryIntoProjection(live, page);
      expect(merged.checkpoints).toBe(live.checkpoints);
      expect(merged.visibleTurnItems[0]?.item).toBe(inherited.item);
      const item = merged.turnItems[0];
      expect(merged.visibleTurnItems[1]?.item).toBe(item);
      expect(item?.type).toBe("checkpoint");
      if (item?.type !== "checkpoint") throw new Error("missing checkpoint");
      expect(item.files).toBe(files);
      expect(item.filesTotal).toBe(totals);
      expect(mergeOlderHistoryIntoProjection(merged, page)).toBe(merged);
    }
  });

  it("rejects late pages for stale checkpoints and rolled-back runs even outside the window", () => {
    const stale = applyOrchestrationV2ProjectionEvent(initial, {
      id: EventId.make("stale"),
      type: "checkpoint.captured",
      threadId: v2ThreadId,
      occurredAt: later,
      payload: { ...checkpoint(1), status: "stale" },
    })!;
    const page = withItem(oldCheckpoint).visibleTurnItems;
    expect(mergeOlderHistoryIntoProjection(stale, page)).toBe(stale);
    const rolled = applyOrchestrationV2ProjectionEvent(initial, rollback)!;
    expect(mergeOlderHistoryIntoProjection(rolled, page)).toBe(rolled);
    expect(mergeOlderHistoryIntoProjection(rolled, withItem(assistant).visibleTurnItems)).toBe(
      rolled,
    );
  });

  const rollback = {
    id: EventId.make("rolled"),
    type: "run.updated" as const,
    threadId: v2ThreadId,
    occurredAt: later,
    payload: { ...queuedRun, id: runId, ordinal: 1, status: "rolled_back" as const },
  };

  function setup() {
    const stateAtom = Atom.make(
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(initial) }),
    );
    const details = createEnvironmentThreadDetailAtoms(() => stateAtom);
    const queue = details.queueWorkflowAtom(ref);
    const checkpoints = details.checkpointSummariesAtom(ref);
    const registry = AtomRegistry.make();
    registry.mount(queue);
    registry.mount(checkpoints);
    let projection = initial;
    return {
      queue: () => registry.get(queue),
      checkpoints: () => registry.get(checkpoints),
      apply: (event: Parameters<typeof applyOrchestrationV2ProjectionEvent>[1]) => {
        projection = applyOrchestrationV2ProjectionEvent(projection, event)!;
        registry.set(
          stateAtom,
          AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(projection) }),
        );
      },
      [Symbol.dispose]: () => registry.dispose(),
    };
  }

  const messageUpdated = (message: OrchestrationV2ConversationMessage) => ({
    id: EventId.make(`event-${message.id}-${message.text.length}`),
    type: "message.updated" as const,
    threadId: v2ThreadId,
    occurredAt: later,
    payload: message,
  });

  it("marks the checkpoint stale as soon as the associated run rolls back", () => {
    using thread = setup();
    expect(thread.checkpoints()[0]?.status).toBe("ready");
    thread.apply(rollback);
    expect(thread.checkpoints()[0]?.status).toBe("stale");
    thread.apply({
      ...rollback,
      id: EventId.make("restored"),
      payload: { ...rollback.payload, status: "completed" },
    });
    expect(thread.checkpoints()[0]?.status).toBe("ready");
  });

  it("keeps the queue workflow through streamed text and follows a queued message edit", () => {
    using thread = setup();
    const first = thread.queue();
    thread.apply(messageUpdated({ ...streamed, text: "Hello", updatedAt: later }));
    thread.apply(messageUpdated({ ...streamed, text: "Hello there", updatedAt: later }));
    expect(thread.queue()).toBe(first);

    thread.apply(messageUpdated({ ...queuedMessage, text: "Then run lint", updatedAt: later }));
    expect(thread.queue()?.queuedRuns.map((queued) => queued.text)).toEqual(["Then run lint"]);
  });

  it("keeps checkpoint summaries through streamed text and follows new assistant messages and checkpoints", () => {
    using thread = setup();
    const first = thread.checkpoints();
    thread.apply(messageUpdated({ ...streamed, text: "Hello", updatedAt: later }));
    thread.apply(messageUpdated({ ...streamed, text: "Hello there", updatedAt: later }));
    expect(thread.checkpoints()).toBe(first);

    const followUp = { ...streamed, id: MessageId.make("message-follow-up"), text: "Done" };
    thread.apply(messageUpdated(followUp));
    expect(thread.checkpoints().map((summary) => summary.assistantMessageId)).toEqual([
      followUp.id,
    ]);

    thread.apply({
      id: EventId.make("checkpoint-2"),
      type: "checkpoint.captured",
      threadId: v2ThreadId,
      occurredAt: later,
      payload: checkpoint(2),
    });
    expect(thread.checkpoints().map((summary) => summary.checkpointTurnCount)).toEqual([1, 2]);
  });

  it("short-circuits queue, queuedCount, checkpointSummaries, and sameThreadStructure on streamed messages in O(1)", () => {
    let slotReads = 0;
    const countReads = <T>(items: ReadonlyArray<T>): ReadonlyArray<T> =>
      new Proxy(items, {
        get(target, key, receiver) {
          if (typeof key === "string" && /^\d+$/.test(key)) slotReads += 1;
          return Reflect.get(target, key, receiver);
        },
      });
    const filler = Array.from({ length: 80 }, (_, index) => ({
      ...streamed,
      id: MessageId.make(`msg-${index}`),
      streaming: false,
      text: `Done ${index}`,
    }));
    const baseProjection: OrchestrationV2ThreadProjection = {
      ...initial,
      messages: countReads([...filler, queuedMessage, streamed]),
    };
    const stateAtom = Atom.make(
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(baseProjection) }),
    );
    const details = createEnvironmentThreadDetailAtoms(() => stateAtom);
    const registry = AtomRegistry.make();
    const queueAtom = details.queueWorkflowAtom(ref);
    const countAtom = details.queuedCountAtom(ref);
    const checkpointsAtom = details.checkpointSummariesAtom(ref);
    registry.mount(queueAtom);
    registry.mount(countAtom);
    registry.mount(checkpointsAtom);
    const initialQueue = registry.get(queueAtom);
    const initialCount = registry.get(countAtom);
    const initialCheckpoints = registry.get(checkpointsAtom);

    const nextProjection = applyOrchestrationV2ProjectionEvent(
      baseProjection,
      messageUpdated({ ...streamed, text: "Hello world", updatedAt: later }),
    )!;
    slotReads = 0;
    expect(sameThreadStructure(baseProjection, nextProjection)).toBe(true);
    registry.set(
      stateAtom,
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(nextProjection) }),
    );
    expect(registry.get(queueAtom)).toBe(initialQueue);
    expect(registry.get(countAtom)).toBe(initialCount);
    expect(registry.get(checkpointsAtom)).toBe(initialCheckpoints);
    expect(slotReads).toBeLessThanOrEqual(8);
    registry.dispose();
  });
});

describe("isolatedTimelineVisibleTurnItemsAtom and reasoningTextAtom", () => {
  const ref = { environmentId: EnvironmentId.make("environment-1"), threadId: v2ThreadId };
  const reasoningItem: OrchestrationV2TurnItem = {
    ...assistant,
    id: TurnItemId.make("item-reasoning"),
    type: "reasoning",
    text: "",
    streaming: true,
  };

  it("holds isolated rows across non-blank reasoning deltas while reasoningTextAtom streams live", () => {
    const state = (projection: OrchestrationV2ThreadProjection) =>
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(projection) });
    const initial = withItem(reasoningItem);
    const stateAtom = Atom.make(state(initial));
    const details = createEnvironmentThreadDetailAtoms(() => stateAtom);
    const isolatedAtom = details.isolatedTimelineVisibleTurnItemsAtom(ref);
    const textAtom = details.reasoningTextAtom(ref, reasoningItem.id);
    const registry = AtomRegistry.make();
    const notify = vi.fn();
    registry.subscribe(isolatedAtom, notify);
    registry.mount(textAtom);
    expect(registry.get(textAtom)).toBe("");

    // Blank -> non-blank notifies isolated rows so thinking becomes visible/expandable.
    const firstNonBlank = replaceItem(initial, {
      ...reasoningItem,
      text: "Step 1",
      updatedAt: later,
    });
    registry.set(stateAtom, state(firstNonBlank));
    const published = registry.get(isolatedAtom);
    expect(published).toBe(firstNonBlank.visibleTurnItems);
    expect(notify).toHaveBeenCalledTimes(1);
    expect(registry.get(textAtom)).toBe("Step 1");

    // Subsequent non-blank deltas hold isolated rows while reasoningTextAtom updates directly.
    const delta2 = replaceItem(firstNonBlank, {
      ...reasoningItem,
      text: "Step 1\nStep 2",
      updatedAt: later,
    });
    registry.set(stateAtom, state(delta2));
    expect(registry.get(isolatedAtom)).toBe(published);
    expect(notify).toHaveBeenCalledTimes(1);
    expect(registry.get(textAtom)).toBe("Step 1\nStep 2");

    // Settling notifies isolated rows.
    const settled = replaceItem(delta2, {
      ...reasoningItem,
      text: "Step 1\nStep 2",
      status: "completed",
      streaming: false,
      updatedAt: later,
    });
    registry.set(stateAtom, state(settled));
    expect(registry.get(isolatedAtom)).toBe(settled.visibleTurnItems);
    expect(notify).toHaveBeenCalledTimes(2);
    registry.dispose();
  });
});

function replaceItem(projection: OrchestrationV2ThreadProjection, item: OrchestrationV2TurnItem) {
  return applyOrchestrationV2ProjectionEvent(projection, {
    id: EventId.make(`event-${item.id}`),
    type: "turn-item.updated",
    threadId: v2ThreadId,
    occurredAt: item.updatedAt,
    payload: item,
  })!;
}

it("matches full structure comparisons across streamed, batched, and reordered updates", () => {
  const message = { ...assistant, ordinal: 2 };
  const reasoning = {
    ...assistant,
    id: TurnItemId.make("reasoning"),
    type: "reasoning" as const,
    ordinal: 1,
  };
  const initial = mergeOlderHistoryIntoProjection(withItem(message), [
    withItem(reasoning).visibleTurnItems[0]!,
  ]);
  const updates = [
    { ...message, text: "Hello", updatedAt: later },
    { ...reasoning, text: "Thinking", updatedAt: later },
    { ...reasoning, text: "Done", status: "completed" as const, streaming: false },
    { ...message, text: "Hello there", updatedAt: later },
    { ...message, text: "Hello there", ordinal: 0 },
    { ...message, text: "More text", ordinal: 0 },
    { ...message, text: "More text", ordinal: 2 },
    { ...message, text: "More text", runId: RunId.make("another-run") },
  ];
  const projections = [initial];
  const withoutHints = (projection: OrchestrationV2ThreadProjection) => ({
    ...projection,
    turnItems: projection.turnItems.slice(),
    visibleTurnItems: projection.visibleTurnItems.slice(),
  });
  const consecutive: boolean[] = [];
  for (const item of updates) {
    const previous = projections.at(-1)!;
    const next = replaceItem(previous, item);
    consecutive.push(sameThreadStructure(previous, next));
    // All earlier snapshots include readers that skip one or several updates in a batch.
    for (const before of projections) {
      expect(sameThreadStructure(before, next)).toBe(
        sameThreadStructure(withoutHints(before), withoutHints(next)),
      );
    }
    projections.push(next);
  }

  // A resumed snapshot can reuse item ids while changing a different row.
  const snapshot = withoutHints(projections[1]!);
  const resumed = replaceItem(snapshot, { ...reasoning, title: "Restored reasoning" });
  const sibling = replaceItem(initial, { ...message, text: "Another stream" });
  const reconnected = replaceItem(resumed, { ...message, text: "Resumed stream" });
  for (const before of [initial, sibling, projections[1]!, resumed]) {
    expect(sameThreadStructure(before, reconnected)).toBe(
      sameThreadStructure(withoutHints(before), withoutHints(reconnected)),
    );
  }
  expect(sameThreadStructure(sibling, reconnected)).toBe(false);
  expect(sameThreadStructure(resumed, reconnected)).toBe(true);

  expect(consecutive).toEqual([true, true, false, true, false, true, false, false]);
  expect(sameThreadStructure(initial, projections[4]!)).toBe(false);
  expect(projections[5]!.visibleTurnItems.map((row) => [row.item.id, row.position])).toEqual([
    [assistant.id, 0],
    [reasoning.id, 1],
  ]);
  expect(projections[7]!.visibleTurnItems.map((row) => [row.item.id, row.position])).toEqual([
    [reasoning.id, 0],
    [assistant.id, 1],
  ]);
});

describe("deriveWorkspaceMutationId", () => {
  const item = (id: string, type: string, status: string) =>
    ({
      item: { id: TurnItemId.make(id), type, status },
    }) as unknown as ThreadStructureVisibleTurnItem;

  it("keys on the latest finished command or file change and the latest checkpoint", () => {
    expect(
      deriveWorkspaceMutationId(
        [
          item("edit", "file_change", "completed"),
          item("reply", "assistant_message", "completed"),
          item("command", "command_execution", "running"),
        ],
        "2026-01-01T00:00:00.000Z",
      ),
    ).toBe(JSON.stringify(["edit", "2026-01-01T00:00:00.000Z"]));
    expect(
      deriveWorkspaceMutationId(
        [item("edit", "file_change", "completed"), item("mcp", "dynamic_tool", "completed")],
        null,
      ),
    ).toBe(JSON.stringify(["mcp", null]));
  });

  it("is null before anything could have touched the workspace", () => {
    expect(deriveWorkspaceMutationId([item("reply", "assistant_message", "completed")], null)).toBe(
      null,
    );
  });
});

describe("streaming tool items and threadOutlineAtom stability", () => {
  const ref = { environmentId: EnvironmentId.make("environment-1"), threadId: v2ThreadId };
  const runningCommand: OrchestrationV2TurnItem = {
    id: TurnItemId.make("item-command"),
    threadId: v2ThreadId,
    runId: RunId.make("run-1"),
    nodeId: null,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: 2,
    status: "running",
    title: "Run tests",
    startedAt: v2Now,
    completedAt: null,
    updatedAt: v2Now,
    type: "command_execution",
    input: "vp test run",
  };

  it("holds quietThreadAtom and threadOutlineAtom across running command and dynamic_tool output deltas", () => {
    const initial: OrchestrationV2ThreadProjection = withItem(runningCommand);
    const stateAtom = Atom.make(
      AsyncResult.success({
        ...EMPTY_ENVIRONMENT_THREAD_STATE,
        data: Option.some<OrchestrationV2ThreadProjection>(initial),
      }),
    );
    const details = createEnvironmentThreadDetailAtoms(() => stateAtom);
    const quietAtom = details.quietThreadAtom(ref);
    const outlineAtom = details.threadOutlineAtom(ref);
    const registry = AtomRegistry.make();
    const notifyQuiet = vi.fn();
    const notifyOutline = vi.fn();
    registry.subscribe(quietAtom, notifyQuiet);
    registry.subscribe(outlineAtom, notifyOutline);

    const firstQuiet = registry.get(quietAtom);
    const firstOutline = registry.get(outlineAtom);

    const push = (projection: OrchestrationV2ThreadProjection) =>
      registry.set(
        stateAtom,
        AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(projection) }),
      );

    // Streaming output from undefined -> chunk 1 -> chunk 2 does not invalidate quiet/outline atoms.
    const chunk1 = replaceItem(initial, {
      ...runningCommand,
      output: "line 1\n",
      updatedAt: later,
    });
    const chunk2 = replaceItem(chunk1, {
      ...runningCommand,
      output: "line 1\nline 2\n",
      updatedAt: later,
    });
    push(chunk1);
    push(chunk2);
    expect(registry.get(quietAtom)).toBe(firstQuiet);
    expect(registry.get(outlineAtom)).toBe(firstOutline);
    expect(notifyQuiet).not.toHaveBeenCalled();
    expect(notifyOutline).not.toHaveBeenCalled();

    // Settling the command updates both quietThreadAtom and threadOutlineAtom.
    const completed = replaceItem(chunk2, {
      ...runningCommand,
      output: "line 1\nline 2\n",
      status: "completed",
      exitCode: 0,
      completedAt: later,
      updatedAt: later,
    });
    push(completed);
    expect(registry.get(quietAtom)).not.toBe(firstQuiet);
    expect(registry.get(outlineAtom)).not.toBe(firstOutline);
    expect(registry.get(outlineAtom)?.items[0]?.status).toBe("completed");
    expect(notifyQuiet).toHaveBeenCalledTimes(1);
    expect(notifyOutline).toHaveBeenCalledTimes(1);
    registry.dispose();
  });

  it("keeps threadOutlineAtom reference stable across unrelated projection updates and preserves unchanged item refs", () => {
    const initial: OrchestrationV2ThreadProjection = withItem(assistant);
    const stateAtom = Atom.make(
      AsyncResult.success({
        ...EMPTY_ENVIRONMENT_THREAD_STATE,
        data: Option.some<OrchestrationV2ThreadProjection>(initial),
      }),
    );
    const details = createEnvironmentThreadDetailAtoms(() => stateAtom);
    const outlineAtom = details.threadOutlineAtom(ref);
    const registry = AtomRegistry.make();
    const notify = vi.fn();
    registry.subscribe(outlineAtom, notify);

    const first = registry.get(outlineAtom);
    expect(first?.items).toHaveLength(1);
    const firstItem = first!.items[0];

    // Changing runs/messages without changing visible turn item outline keeps exact reference.
    registry.set(
      stateAtom,
      AsyncResult.success({
        ...EMPTY_ENVIRONMENT_THREAD_STATE,
        data: Option.some({ ...initial, runs: [], messages: [] }),
      }),
    );
    expect(registry.get(outlineAtom)).toBe(first);
    expect(notify).not.toHaveBeenCalled();

    // Adding a second visible item updates the outline while preserving the first item reference.
    const secondItem: OrchestrationV2TurnItem = { ...runningCommand, ordinal: 3 };
    const withSecond: OrchestrationV2ThreadProjection = {
      ...initial,
      turnItems: [...initial.turnItems, secondItem],
      visibleTurnItems: [
        ...initial.visibleTurnItems,
        {
          position: 1,
          visibility: "local",
          sourceThreadId: v2ThreadId,
          sourceItemId: secondItem.id,
          item: secondItem,
        },
      ],
    };
    registry.set(
      stateAtom,
      AsyncResult.success({ ...EMPTY_ENVIRONMENT_THREAD_STATE, data: Option.some(withSecond) }),
    );
    const updated = registry.get(outlineAtom);
    expect(updated).not.toBe(first);
    expect(updated?.items).toHaveLength(2);
    expect(updated?.items[0]).toBe(firstItem);
    expect(updated?.items[1]?.id).toBe(secondItem.id);
    expect(notify).toHaveBeenCalledTimes(1);
    registry.dispose();
  });
});
